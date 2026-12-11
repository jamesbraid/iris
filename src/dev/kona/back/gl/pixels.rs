//! GL pixel operations: the pixel-store, transfer and zoom state, draw, read and copy of
//! pixel rectangles, bitmaps and the accumulation buffer.
//!
//! The tokens and their layouts are the definitions table's section on GL pixel
//! operations. What the table grades established is taken as stated. Where it grades
//! a thing inferred or unknown, this model makes the simplest choice and says so at the
//! choice; each is counted in `Counts`, which `kona status` shows. The choices:
//!
//! - The pixel path is the standard OpenGL one: unpack, scale and bias, index shift and
//!   offset, the pixel maps, then a fragment at each destination pixel (zoom by replication)
//!   through the fragment operations after ownership and the stipples, with the raster
//!   position's colour and depth. The table records the pipe's state but not which stages
//!   it runs, so the stages are GL's (approximated). Post-convolution and post-colour-matrix
//!   scale and bias are stored and not applied (counted).
//! - A packed type's component layout is the public one (the table does not record the
//!   pipe's unpacker): the format's components from the high bits down. Format 8 (the ABGR
//!   extension) is read and written with its components in the order alpha, blue, green,
//!   red, in the plain types and, by the same rule, the packed ones (inferred: its packed
//!   layouts are not recorded either, and a refusal left the client waiting for the reply).
//!   Formats 9 and 10 (CMYK and CMYKA) are sized by the pipe's component table (four and five
//!   components) so the words that follow a header are consumed, and refused. Type codes 14 to
//!   20 are refused (their element sizes are known, their bit layouts are not).
//! - A colour-index image drawn into a window of colours goes through the index-to-colour
//!   pixel maps when they are loaded, else as an eight-bit grey (the model's own). Drawn into a
//!   colour-index window it is written as indices: the index through the shift, offset and
//!   index-to-index map, to the window's width, at the shift the scan-out reads
//!   (`Gl::index_word_of`). A copy in such a window moves indices the same way.
//! - Accumulation keeps one float per component in the layout's accumulation words (three
//!   words, or four with alpha). The storage format in frame-buffer memory is unknown, so the
//!   floats are the model's own. An operation is one pass, except that a value of exactly 1.0
//!   (which overflows the 13-bit value field, inferred) runs accumulate and add twice at 0.5,
//!   load as a load at 0.5 then an accumulate at 0.5, and multiply by 1.0 as nothing; a return
//!   is always one pass (established). A return writes the draw buffers under the colour
//!   mask and ownership, and no blend or test.
//! - A read's reply is the packed image at offset 8 of the return page when it is within
//!   `READ_REPLY_LIMIT` bytes, led by the destination's byte offset in its first word. Its rows
//!   are the width's own bytes: the client lays them out under the pack alignment, row length and
//!   skips (inferred from the client). A bigger read comes inside a select-feed bracket and goes
//!   to the bracket's buffer by DMA in the finished layout, the whole pack record applied
//!   (`read_dma`, inferred). A bigger read with no bracket, a video-source copy and the
//!   convolution queries'
//!   wider replies are not modelled (counted).
//! - A colour-index read in a colour-index window takes the indices from the same colour words
//!   the draw wrote (`Gl::ci`), through the index shift, offset and index map. In a window of
//!   colours it has nothing to read and is refused.
//! - The overlap query (token 0x110) answers whether the copy's source and destination
//!   rectangles meet. The convolution overlap query's reply (0x115) is that bit and nothing
//!   else; the single-component query (0x116) answers a zero word (the table says it is a
//!   result record's mode word, whose contents are unknown).
//! - The table's word-count column gives tokens 0x005, 0x006, 0x03a and 0x111 seven, seven,
//!   seven and one words. The front end frames them with eight, nine, eight and two, which is
//!   what the recording and the table's text show (the recording's bitmaps are eight words
//!   and an image); the model follows the framer.

use super::state::{f, Gl};
use super::vertex::{colour13, depth32};
use crate::dev::gl::math;
use crate::dev::kona::back::raster::ops::{blend_add, ownership_plane, to8, unpack_colour, BlendEq, BlendFactor, FULL};
use crate::dev::kona::back::raster::pixel::Planes;
use crate::dev::kona::back::raster::DrawState;
use crate::dev::kona::back::store::layout::wide;
use crate::dev::kona::back::store::{Store, StoreOp, WordArray, DID_PLANE};
use crate::dev::kona::defs::pixel::*;
use crate::dev::kona::defs::*;
use crate::dev::kona::stream::Stream;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Most values a pixel map keeps. The pipe's and the client's table sizes are unknown (model cap).
pub const MAP_LIMIT: u32 = 1 << 16;

/// A pixel-store record: the unpack side's or the pack side's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub swap_bytes: bool,
    pub lsb_first: bool,
    pub row_length: u32,
    pub skip_rows: u32,
    pub skip_pixels: u32,
    pub alignment: u32,
    /// Skip images, image height, skip volumes and image depth, kept and unused (no volumes).
    pub volume: [u32; 4],
}

impl Default for Record {
    fn default() -> Self {
        Record { swap_bytes: false, lsb_first: false, row_length: 0, skip_rows: 0, skip_pixels: 0, alignment: 4, volume: [0; 4] }
    }
}

impl Record {
    /// The record display-list images are read with: unpadded.
    fn list() -> Record {
        Record { alignment: 1, ..Record::default() }
    }

    /// Set the field a name in a group (0 to 5 from the group's base) or a volume name
    /// stands for. An alignment other than 1, 2, 4 and 8 is stored and gives the pipe a zero
    /// mask (inferred from its table), which `mask` returns.
    fn set(&mut self, index: u32, value: u32) {
        match index {
            0 => self.swap_bytes = value != 0,
            1 => self.lsb_first = value != 0,
            2 => self.row_length = value,
            3 => self.skip_rows = value,
            4 => self.skip_pixels = value,
            5 => self.alignment = value,
            _ => {}
        }
    }

    fn mask(&self) -> usize {
        match self.alignment {
            2 => 1,
            4 => 3,
            8 => 7,
            _ => 0,
        }
    }

    fn visit<S: Stream>(&mut self, s: &mut S) {
        // Every field is named, so a new one fails to compile until it is saved here or left out on purpose.
        let Self { swap_bytes: _, lsb_first: _, row_length: _, skip_rows: _, skip_pixels: _, alignment: _, volume: _ } = self;
        s.bool(&mut self.swap_bytes);
        s.bool(&mut self.lsb_first);
        s.u32(&mut self.row_length);
        s.u32(&mut self.skip_rows);
        s.u32(&mut self.skip_pixels);
        s.u32(&mut self.alignment);
        s.u32s(&mut self.volume);
    }
}

/// A pixel map's values and the form they arrived in (float, or an unsigned integer of 32 or 16 bits,
/// which a colour lookup divides down to 0 to 1).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Map {
    pub max: f32,
    pub values: Vec<f32>,
}

impl Map {
    fn at(&self, v: f32) -> f32 {
        let n = self.values.len();
        let i = (v.clamp(0.0, 1.0) * (n - 1) as f32 + 0.5) as usize;
        let raw = self.values[i.min(n - 1)];
        if self.max > 0.0 { raw / self.max } else { raw }
    }

    /// An integer lookup (index or stencil), clamped to the table.
    fn index(&self, i: i64) -> i64 {
        let n = self.values.len() as i64;
        self.values[i.clamp(0, n - 1) as usize] as i64
    }
}

/// The current raster position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RasterPos {
    pub valid: bool,
    /// Window x and y, and depth as 32 bits.
    pub x: f32,
    pub y: f32,
    pub z: u32,
    pub colour: [f32; 4],
    /// The colour index and texture coordinates current when the position was set. Not saved (the
    /// layout is shared with version 1 states), so a load resets them.
    pub index: f32,
    pub texture: [f32; 4],
}

impl Default for RasterPos {
    fn default() -> Self {
        RasterPos { valid: true, x: 0.0, y: 0.0, z: 0, colour: [1.0; 4], index: 0.0, texture: [0.0, 0.0, 0.0, 1.0] }
    }
}

/// What a context's pixel operations keep.
#[derive(Clone, Debug, PartialEq)]
pub struct Pixels {
    pub unpack: Record,
    pub pack: Record,
    pub scale: [f32; 4],
    pub bias: [f32; 4],
    pub depth_scale: f32,
    pub depth_bias: f32,
    pub index_shift: i32,
    pub index_offset: i32,
    pub map_colour: bool,
    pub map_stencil: bool,
    /// Post-convolution scales then biases, post-colour-matrix scales then biases.
    pub post: [f32; 16],
    pub zoom: [f32; 2],
    pub maps: BTreeMap<u32, Map>,
    /// Between a suspend's save and its restore the fixed-function stages are off.
    pub suspended: bool,
    /// Which record a suspend switched the unpack side to: 0 the context's own.
    pub records: u32,
    /// The read buffer: 1 front, 2 back; None is the draw default.
    pub read: Option<u32>,
    pub pos: RasterPos,
    pub accum_clear: [f32; 4],
    /// A draw announced by DMA waits here for its packet: the header words.
    pub pending: Option<[u32; 8]>,
}

impl Default for Pixels {
    fn default() -> Self {
        let mut post = [0.0; 16];
        post[..4].fill(1.0);
        post[8..12].fill(1.0);
        Pixels {
            unpack: Record::default(),
            pack: Record::default(),
            scale: [1.0; 4],
            bias: [0.0; 4],
            depth_scale: 1.0,
            depth_bias: 0.0,
            index_shift: 0,
            index_offset: 0,
            map_colour: false,
            map_stencil: false,
            post,
            zoom: [1.0; 2],
            maps: BTreeMap::new(),
            suspended: false,
            records: 0,
            read: None,
            pos: RasterPos::default(),
            accum_clear: [0.0; 4],
            pending: None,
        }
    }
}

impl Pixels {
    pub fn visit<S: Stream>(&mut self, s: &mut S) {
        // Every field is named, so a new one fails to compile until it is saved here or left out on purpose.
        let Self { unpack: _, pack: _, scale: _, bias: _, depth_scale: _, depth_bias: _, index_shift: _, index_offset: _, map_colour: _, map_stencil: _, post: _, zoom: _, maps: _, suspended: _, records: _, read: _, pos: _, accum_clear: _, pending: _ } = self;
        self.unpack.visit(s);
        self.pack.visit(s);
        s.f32s(&mut self.scale);
        s.f32s(&mut self.bias);
        s.f32(&mut self.depth_scale);
        s.f32(&mut self.depth_bias);
        s.i32(&mut self.index_shift);
        s.i32(&mut self.index_offset);
        s.bool(&mut self.map_colour);
        s.bool(&mut self.map_stencil);
        s.f32s(&mut self.post);
        s.f32s(&mut self.zoom);
        let mut n = self.maps.len() as u32;
        s.u32(&mut n);
        if s.loading() {
            self.maps.clear();
            for _ in 0..n.min(64) {
                if !s.ok() {
                    break;
                }
                let (mut name, mut max, mut bits) = (0u32, 0f32, Vec::new());
                s.u32(&mut name);
                s.f32(&mut max);
                s.vec_u32(&mut bits);
                self.maps.insert(name, Map { max, values: bits.into_iter().map(f32::from_bits).collect() });
            }
        } else {
            for (name, m) in &self.maps {
                let (mut name, mut max, mut bits) = (*name, m.max, m.values.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
                s.u32(&mut name);
                s.f32(&mut max);
                s.vec_u32(&mut bits);
            }
        }
        s.bool(&mut self.suspended);
        s.u32(&mut self.records);
        s.opt(&mut self.read, |s, v| s.u32(v));
        s.bool(&mut self.pos.valid);
        s.f32(&mut self.pos.x);
        s.f32(&mut self.pos.y);
        s.u32(&mut self.pos.z);
        s.f32s(&mut self.pos.colour);
        if s.loading() {
            (self.pos.index, self.pos.texture) = (RasterPos::default().index, RasterPos::default().texture);
        }
        s.f32s(&mut self.accum_clear);
        let mut has = self.pending.is_some();
        s.bool(&mut has);
        if has {
            let mut h = self.pending.unwrap_or_default();
            s.u32s(&mut h);
            self.pending = Some(h);
        } else {
            self.pending = None;
        }
    }

    /// The unpack record in force: a suspend can switch to a fixed one.
    pub fn unpack_in_force(&self) -> Record {
        match self.records {
            SUSPEND_USE_DEFAULT_RECORDS => Record::default(),
            SUSPEND_USE_LIST_RECORD => Record::list(),
            _ => self.unpack,
        }
    }
}

/// What the pixel operations did, for `kona status`.
#[derive(Clone, Debug, Default)]
pub struct Counts {
    pub draws: u64,
    pub reads: u64,
    pub copies: u64,
    pub bitmaps: u64,
    pub accumulations: u64,
    pub fragments: u64,
    /// Operations refused for a format or type the model does not know, or an image too short.
    pub refused: u64,
    /// Draws, copies and bitmaps with an invalid raster position, which draw nothing.
    pub invalid_position: u64,
    /// Reads delivered by DMA to a select-feed bracket's buffer.
    pub read_by_dma: u64,
    /// Reads too big for the return page that came with no bracket open, so with no buffer to go
    /// to: not answered.
    pub read_no_buffer: u64,
    /// Queries answered with a model choice (overlap, convolution overlap, single component).
    pub queries: u64,
    /// Transfers that had post-convolution or post-colour-matrix terms set, which are not applied.
    pub post_stages_ignored: u64,
    /// Colour-index images drawn without an index-to-colour map.
    pub index_without_map: u64,
    /// Pixel maps longer than `MAP_LIMIT`, or named in none of the groups.
    pub maps_refused: u64,
    /// Parameter names the transfer or store tokens did not recognise.
    pub unknown_names: u64,
    /// Tokens nothing sends (the float and integer sibling forms), seen anyway.
    pub unsent: u64,
    /// Current-raster-position token 0x10e, whose words the table does not describe.
    pub list_positions: u64,
    /// Draw announced by DMA whose packet arrived.
    pub dma_draws: u64,
    /// The `Miss` reasons already reported, and the reports the caller has yet to send.
    pub misses: u32,
    pub notes: Vec<String>,
}

/// Why a draw took the general float path instead of `plain_store`.
#[derive(Clone, Copy, Debug)]
enum Miss {
    GpuStore,
    Format,
    Fragment,
    Transfer,
    Zoom,
    Position,
    Data,
    Clip,
    Colour,
    /// A 12-bit window blended over what it holds: the fast path has no 12-bit blend.
    Wide,
}

impl Counts {
    pub fn render(&self) -> String {
        format!(
            "{} draws ({} by DMA), {} reads, {} copies, {} bitmaps, {} accumulations; {} fragments; {} refused, {} with no valid raster position, {} reads by DMA, {} reads too big for the page with no buffer, {} queries answered by the model, {} transfers with post stages not applied, {} index images without a map, {} maps refused, {} unknown names, {} unsent tokens, {} list positions",
            self.draws, self.dma_draws, self.reads, self.copies, self.bitmaps, self.accumulations, self.fragments, self.refused, self.invalid_position, self.read_by_dma, self.read_no_buffer, self.queries, self.post_stages_ignored, self.index_without_map, self.maps_refused, self.unknown_names, self.unsent, self.list_positions
        )
    }
}

/// The tokens `command` takes.
pub const fn is_state(selector: u32) -> bool {
    matches!(
        selector,
        SET_PIXEL_STORE_PARAMETER_INTEGER_FORM
            | SET_PIXEL_STORE_PARAMETER_FLOAT_FORM
            | SET_PIXEL_TRANSFER_PARAMETER_FLOAT_FORM
            | SET_PIXEL_TRANSFER_PARAMETER_INTEGER_FORM
            | SET_PIXEL_ZOOM_FACTORS
            | SUSPEND_PIXEL_MODE_STATE_AROUND_TRANSFER
            | LOAD_PIXEL_MAP_FLOAT_VALUES
            | LOAD_PIXEL_MAP_UNSIGNED_32_BIT_VALUES
            | LOAD_PIXEL_MAP_UNSIGNED_16_BIT_VALUES
            | SELECT_READ_BUFFER
            | SET_ACCUMULATION_BUFFER_CLEAR_VALUE
            | SET_RASTER_POSITION_2_COMPONENTS_DOUBLE..=SET_RASTER_POSITION_4_COMPONENTS_SHORT
            | SET_CURRENT_RASTER_POSITION
    )
}

/// The tokens whose data run `Job::Data` brings back.
pub fn is_data(selector: u32) -> bool {
    matches!(selector, LOAD_PIXEL_MAP_FLOAT_VALUES | LOAD_PIXEL_MAP_UNSIGNED_32_BIT_VALUES | LOAD_PIXEL_MAP_UNSIGNED_16_BIT_VALUES | DRAW_PIXEL_RECTANGLE_FROM_HOST_DATA | DRAW_BITMAP_FROM_DISPLAY_LIST | DRAW_BITMAP)
}

/// The tokens that read or write the planes: they wait for the drawing queued before them.
pub const fn is_plane(selector: u32) -> bool {
    matches!(selector, DRAW_BITMAP_FROM_DISPLAY_LIST | DRAW_BITMAP | DRAW_PIXEL_RECTANGLE_FROM_HOST_DATA | COPY_PIXEL_RECTANGLE_WITHIN_FRAME_BUFFER | READ_PIXEL_RECTANGLE_BACK_TO_HOST | ACCUMULATION_BUFFER_OPERATION | ASK_WHETHER_COPY_SOURCE_OVERLAPS_ITS_DESTINATION | ASK_WHETHER_CONVOLUTION_COPY_OVERLAPS | RESOLVE_WHETHER_PIXEL_FORMAT_IS_SINGLE_COMPONENT)
}

/// Pixel-state tokens: stored in the context, no plane touched. False for a token not
/// in `is_state`. (The stored values are GL's names and values as the client sends them.)
pub fn command(gl: &mut Gl, c: &mut Counts, selector: u32, a: &[u32]) -> bool {
    let p = &mut gl.pix;
    match (selector, a) {
        (SET_PIXEL_STORE_PARAMETER_INTEGER_FORM, &[name, value]) => {
            let g = |base: u32| (name >= base && name < base + STORE_NAMES).then(|| name - base);
            match name {
                UNPACK_SKIP_IMAGES | UNPACK_IMAGE_HEIGHT | UNPACK_SKIP_VOLUMES | UNPACK_IMAGE_DEPTH => p.unpack.volume[[UNPACK_SKIP_IMAGES, UNPACK_IMAGE_HEIGHT, UNPACK_SKIP_VOLUMES, UNPACK_IMAGE_DEPTH].iter().position(|&n| n == name).unwrap_or(0)] = value,
                PACK_SKIP_IMAGES | PACK_IMAGE_HEIGHT | PACK_SKIP_VOLUMES | PACK_IMAGE_DEPTH => p.pack.volume[[PACK_SKIP_IMAGES, PACK_IMAGE_HEIGHT, PACK_SKIP_VOLUMES, PACK_IMAGE_DEPTH].iter().position(|&n| n == name).unwrap_or(0)] = value,
                _ => match (g(UNPACK_BASE), g(PACK_BASE)) {
                    (Some(i), _) => p.unpack.set(i, value),
                    (_, Some(i)) => p.pack.set(i, value),
                    _ => c.unknown_names += 1,
                },
            }
            true
        }
        (SET_PIXEL_STORE_PARAMETER_FLOAT_FORM | SET_PIXEL_TRANSFER_PARAMETER_INTEGER_FORM, _) => {
            c.unsent += 1;
            true
        }
        (SET_PIXEL_TRANSFER_PARAMETER_FLOAT_FORM, &[name, value]) => {
            let v = f(value);
            match name {
                RED_SCALE => p.scale[0] = v,
                GREEN_SCALE => p.scale[1] = v,
                BLUE_SCALE => p.scale[2] = v,
                ALPHA_SCALE => p.scale[3] = v,
                RED_BIAS => p.bias[0] = v,
                GREEN_BIAS => p.bias[1] = v,
                BLUE_BIAS => p.bias[2] = v,
                ALPHA_BIAS => p.bias[3] = v,
                DEPTH_SCALE => p.depth_scale = v,
                DEPTH_BIAS => p.depth_bias = v,
                // The client rounds half away from zero and sends an integer.
                INDEX_SHIFT => p.index_shift = value as i32,
                INDEX_OFFSET => p.index_offset = value as i32,
                MAP_COLOUR => p.map_colour = value != 0,
                MAP_STENCIL => p.map_stencil = value != 0,
                n if (POST_CONVOLUTION_SCALE..POST_CONVOLUTION_SCALE + 8).contains(&n) => p.post[(n - POST_CONVOLUTION_SCALE) as usize] = v,
                n if (POST_COLOUR_MATRIX_SCALE..POST_COLOUR_MATRIX_SCALE + 8).contains(&n) => p.post[8 + (n - POST_COLOUR_MATRIX_SCALE) as usize] = v,
                _ => c.unknown_names += 1,
            }
            true
        }
        (SET_PIXEL_ZOOM_FACTORS, &[x, y]) => {
            p.zoom = [f(x), f(y)];
            true
        }
        // Word 0 says which record the unpack side uses, and bit 29 of the mode word switches to it
        // (the client's own records otherwise). Mode zero restores; bit 30 saves, and turns the
        // fixed-function stages off.
        (SUSPEND_PIXEL_MODE_STATE_AROUND_TRANSFER, &[selector, mode]) => {
            p.suspended = mode & SUSPEND_SAVE != 0;
            p.records = if mode & SUSPEND_SWITCH_RECORDS != 0 && matches!(selector, SUSPEND_USE_DEFAULT_RECORDS | SUSPEND_USE_LIST_RECORD) { selector } else { 0 };
            true
        }
        (LOAD_PIXEL_MAP_FLOAT_VALUES | LOAD_PIXEL_MAP_UNSIGNED_32_BIT_VALUES | LOAD_PIXEL_MAP_UNSIGNED_16_BIT_VALUES, _) => true,
        (SELECT_READ_BUFFER, &[mask]) => {
            p.read = Some(match mask {
                gl::FRONT | gl::FRONT_LEFT | gl::RIGHT => 1,
                gl::BACK | gl::BACK_LEFT => 2,
                _ => 1,
            });
            true
        }
        (SET_ACCUMULATION_BUFFER_CLEAR_VALUE, &[r, g, b, al]) => {
            p.accum_clear = [f(r), f(g), f(b), f(al)];
            true
        }
        (SET_CURRENT_RASTER_POSITION, _) => {
            c.list_positions += 1;
            true
        }
        (SET_RASTER_POSITION_2_COMPONENTS_FLOAT, &[x, y]) => raster_position(gl, [f(x), f(y), 0.0, 1.0]),
        (SET_RASTER_POSITION_3_COMPONENTS_FLOAT, &[x, y, z]) => raster_position(gl, [f(x), f(y), f(z), 1.0]),
        (SET_RASTER_POSITION_4_COMPONENTS_FLOAT, &[x, y, z, w]) => raster_position(gl, [f(x), f(y), f(z), f(w)]),
        (SET_RASTER_POSITION_2_COMPONENTS_32_BIT_INTEGER, &[x, y]) => raster_position(gl, [x as i32 as f32, y as i32 as f32, 0.0, 1.0]),
        (SET_RASTER_POSITION_3_COMPONENTS_32_BIT_INTEGER, &[x, y, z]) => raster_position(gl, [x as i32 as f32, y as i32 as f32, z as i32 as f32, 1.0]),
        (SET_RASTER_POSITION_4_COMPONENTS_32_BIT_INTEGER, &[x, y, z, w]) => raster_position(gl, [x as i32 as f32, y as i32 as f32, z as i32 as f32, w as i32 as f32]),
        // A short in each word's low half (inferred: the table counts one word a component).
        (SET_RASTER_POSITION_2_COMPONENTS_SHORT, &[x, y]) => raster_position(gl, [x as i16 as f32, y as i16 as f32, 0.0, 1.0]),
        (SET_RASTER_POSITION_3_COMPONENTS_SHORT, &[x, y, z]) => raster_position(gl, [x as i16 as f32, y as i16 as f32, z as i16 as f32, 1.0]),
        (SET_RASTER_POSITION_4_COMPONENTS_SHORT, &[x, y, z, w]) => raster_position(gl, [x as i16 as f32, y as i16 as f32, z as i16 as f32, w as i16 as f32]),
        // The double forms: two words a component, high word first (as the matrix doubles are).
        (SET_RASTER_POSITION_2_COMPONENTS_DOUBLE, &[..]) if a.len() == 4 => raster_position(gl, [double(a, 0), double(a, 1), 0.0, 1.0]),
        (SET_RASTER_POSITION_3_COMPONENTS_DOUBLE, &[..]) if a.len() == 6 => raster_position(gl, [double(a, 0), double(a, 1), double(a, 2), 1.0]),
        (SET_RASTER_POSITION_4_COMPONENTS_DOUBLE, &[..]) if a.len() == 8 => raster_position(gl, [double(a, 0), double(a, 1), double(a, 2), double(a, 3)]),
        _ => false,
    }
}

fn double(a: &[u32], i: usize) -> f32 {
    f64::from_bits((a[2 * i] as u64) << 32 | a[2 * i + 1] as u64) as f32
}

/// Take a pixel map: four header words and the values, as the framer hands them (`a` is the
/// header, `words` the values). Only the map names the table lists are kept.
pub fn load_map(gl: &mut Gl, c: &mut Counts, selector: u32, a: &[u32], words: &[u32]) {
    let (max, value): (f32, fn(u32) -> f32) = match selector {
        LOAD_PIXEL_MAP_FLOAT_VALUES => (0.0, f),
        LOAD_PIXEL_MAP_UNSIGNED_32_BIT_VALUES => (4_294_967_295.0, |w| w as f32),
        _ => (65_535.0, |w| (w & 0xffff) as f32),
    };
    let name = a.first().copied().unwrap_or(0);
    let known = (MAP_INDEX_TO_INDEX..MAP_INDEX_TO_INDEX + 2 + 4 + 4).contains(&name);
    if !known || words.is_empty() || words.len() as u32 > MAP_LIMIT {
        c.maps_refused += 1;
        return;
    }
    gl.pix.maps.insert(name, Map { max, values: words.iter().map(|&w| value(w)).collect() });
}

/// The current raster position from an object-space position: through the model-view and
/// projection matrices, valid when inside the clip volume; colour the current colour (unlit:
/// the model's own, as lighting at the raster position is not modelled).
fn raster_position(gl: &mut Gl, p: [f32; 4]) -> bool {
    let e = math::xform(gl.mv.get(), p);
    let h = math::xform(gl.proj.get(), e);
    let w = h[3];
    let valid = w > 0.0 && h[..3].iter().all(|v| v.abs() <= w);
    let [vx, vy, vw, vh] = gl.raster.viewport;
    let [dn, df] = gl.raster.depth_range;
    let (nx, ny, nz) = if w > 0.0 { (h[0] / w, h[1] / w, h[2] / w) } else { (0.0, 0.0, 0.0) };
    gl.pix.pos = RasterPos { valid, x: vx + (nx + 1.0) * 0.5 * vw, y: vy + (ny + 1.0) * 0.5 * vh, z: depth32(dn + (nz * 0.5 + 0.5) * (df - dn)), colour: gl.draw_colour(), index: gl.index, texture: gl.texcoord };
    true
}

// ---- Images ----

/// A pixel rectangle's components, by the kind of data.
#[derive(Clone, Debug, PartialEq)]
pub enum Plane {
    Colour(Vec<[f32; 4]>),
    Index(Vec<i64>),
    Stencil(Vec<i64>),
    Depth(Vec<f32>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub plane: Plane,
}

/// Components in a pixel of `format`, or None for a code the model does not know.
fn components(format: u32) -> Option<usize> {
    match format {
        FORMAT_RED | FORMAT_GREEN | FORMAT_BLUE | FORMAT_ALPHA | FORMAT_LUMINANCE | FORMAT_COLOUR_INDEX | FORMAT_STENCIL | FORMAT_DEPTH => Some(1),
        FORMAT_LUMINANCE_ALPHA => Some(2),
        FORMAT_RGB => Some(3),
        FORMAT_RGBA | FORMAT_ABGR | FORMAT_CMYK => Some(4),
        FORMAT_CMYKA => Some(5),
        _ => None,
    }
}

/// Bytes in an element of `ty`, or the whole pixel for a packed type (flag second).
fn element_bytes(ty: u32) -> Option<(usize, bool)> {
    match ty {
        TYPE_BYTE | TYPE_UNSIGNED_BYTE => Some((1, false)),
        TYPE_SHORT | TYPE_UNSIGNED_SHORT => Some((2, false)),
        TYPE_INT | TYPE_UNSIGNED_INT | TYPE_FLOAT => Some((4, false)),
        TYPE_3_3_2 => Some((1, true)),
        TYPE_4_4_4_4 | TYPE_5_5_5_1 => Some((2, true)),
        TYPE_8_8_8_8 | TYPE_10_10_10_2 => Some((4, true)),
        _ => None,
    }
}

/// Bytes a pixel takes (a bitmap's is one bit: reported as 0 here and handled by the callers).
fn pixel_bytes(format: u32, ty: u32) -> Option<usize> {
    let n = components(format)?;
    if ty == TYPE_BITMAP {
        return (n == 1).then_some(0);
    }
    let (b, packed) = element_bytes(ty)?;
    if packed {
        // A packed type is a whole pixel: RGB for the 3-3-2 form, RGBA (or ABGR) for the others.
        let want = if ty == TYPE_3_3_2 { 3 } else { 4 };
        return (n == want && !(format == FORMAT_ABGR && ty == TYPE_3_3_2)).then_some(b);
    }
    Some(b * n)
}

/// An element's bytes as an unsigned integer in the client's order, swapped if asked.
fn word_at(bytes: &[u8], at: usize, n: usize, swap: bool) -> Option<u32> {
    let s = bytes.get(at..at + n)?;
    let mut v = 0u32;
    if swap {
        for &b in s.iter().rev() {
            v = v << 8 | b as u32;
        }
    } else {
        for &b in s {
            v = v << 8 | b as u32;
        }
    }
    Some(v)
}

/// An element as a number in 0 to 1 (signed types: -1 to 1 by GL's rule), or for an index or
/// stencil image the integer itself.
fn element(bytes: &[u8], at: usize, ty: u32, swap: bool, integer: bool) -> Option<f32> {
    let (n, _) = element_bytes(ty)?;
    let w = word_at(bytes, at, n, swap)?;
    Some(match ty {
        TYPE_FLOAT => f32::from_bits(w),
        _ if integer => match ty {
            TYPE_BYTE => w as u8 as i8 as f32,
            TYPE_SHORT => w as u16 as i16 as f32,
            TYPE_INT => w as i32 as f32,
            _ => w as f32,
        },
        TYPE_UNSIGNED_BYTE => w as f32 / 255.0,
        TYPE_UNSIGNED_SHORT => w as f32 / 65535.0,
        TYPE_UNSIGNED_INT => (w as f64 / 4_294_967_295.0) as f32,
        TYPE_BYTE => (2.0 * (w as u8 as i8) as f32 + 1.0) / 255.0,
        TYPE_SHORT => (2.0 * (w as u16 as i16) as f32 + 1.0) / 65535.0,
        TYPE_INT => ((2.0 * (w as i32) as f64 + 1.0) / 4_294_967_295.0) as f32,
        _ => return None,
    })
}

/// A packed pixel's components, public layouts: red, green, blue, alpha from the high bits.
fn unpack_packed(ty: u32, w: u32) -> [f32; 4] {
    let g = |shift: u32, bits: u32| ((w >> shift) & ((1 << bits) - 1)) as f32 / ((1u32 << bits) - 1) as f32;
    match ty {
        TYPE_3_3_2 => [g(5, 3), g(2, 3), g(0, 2), 1.0],
        TYPE_4_4_4_4 => [g(12, 4), g(8, 4), g(4, 4), g(0, 4)],
        TYPE_5_5_5_1 => [g(11, 5), g(6, 5), g(1, 5), g(0, 1)],
        TYPE_8_8_8_8 => [g(24, 8), g(16, 8), g(8, 8), g(0, 8)],
        _ => [g(22, 10), g(12, 10), g(2, 10), g(0, 2)],
    }
}

/// Bytes a draw's header has the stream carry. The pipe computes this from the unpack state.
#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub w: u32,
    pub h: u32,
    pub format: u32,
    pub ty: u32,
    pub offset: u32,
    pub dma: bool,
    pub row_mode: u32,
    pub column: u32,
}

impl Header {
    /// The eight words of a pixel draw's header (section 7.15).
    pub fn parse(a: &[u32]) -> Option<Header> {
        let a: &[u32; 8] = a.get(..8)?.try_into().ok()?;
        Some(Header { w: a[0], h: a[1], format: a[2], ty: a[3], offset: a[4] & 3, dma: a[5] != 0, row_mode: a[6], column: a[7] })
    }

    fn geometry(&self, rec: &Record) -> Option<Geometry> {
        let p = pixel_bytes(self.format, self.ty)?;
        let bits = self.ty == TYPE_BITMAP;
        // A row length below the width puts a row's end before its start: no size, and the draw is refused (counted).
        if rec.row_length != 0 && rec.row_length < self.w {
            return None;
        }
        let rl = if rec.row_length > 0 { rec.row_length } else { self.w } as usize;
        let r = if bits { rl.div_ceil(8) } else { rl * p };
        let mask = rec.mask();
        let s = (r + mask) & !mask;
        // The unpack state is the guest's: a size past the limit is no size, and the draw is refused (counted).
        let skip = (rec.skip_rows as usize).checked_mul(s)?.checked_add(if bits { rec.skip_pixels as usize / 8 } else { rec.skip_pixels as usize * p })?;
        Some(Geometry { p, bits, row: r, stride: s, start: (self.offset as usize).checked_add(skip)?, bit_skip: if bits { rec.skip_pixels as usize % 8 } else { 0 } })
    }

    /// The words the image takes in the stream, or None for a format or type the model does not know.
    pub fn image_words(&self, rec: &Record) -> Option<u32> {
        let g = self.geometry(rec)?;
        let h = self.h as usize;
        if h == 0 || self.w == 0 {
            return Some(0);
        }
        if self.row_mode == 0 {
            let total = g.stride.checked_mul(h)?.checked_sub(g.stride.checked_sub(g.row)?)?;
            u32::try_from(g.start.checked_add(total)?.div_ceil(4) - g.start / 4).ok()
        } else {
            // A row's first byte sits at `(start + j * stride) % 4`, which repeats every four rows.
            let row = |j: usize| (g.start.wrapping_add(j.wrapping_mul(g.stride)) % 4 + g.row).div_ceil(4) as u64;
            let (cycles, rest) = (h / 4, h % 4);
            let sum = (cycles as u64).checked_mul((0..4).map(row).sum::<u64>())?.checked_add((0..rest).map(row).sum::<u64>())?;
            u32::try_from(sum).ok()
        }
    }
}

struct Geometry {
    p: usize,
    bits: bool,
    row: usize,
    stride: usize,
    start: usize,
    bit_skip: usize,
}

/// Where each of `ht` rows starts in the draw's bytes.
fn row_offsets(g: &Geometry, row_mode: u32, ht: usize) -> Vec<usize> {
    let mut row_at = Vec::with_capacity(ht);
    let mut block = 0usize;
    for j in 0..ht {
        if row_mode == 0 {
            row_at.push(g.start % 4 + j * g.stride);
        } else {
            let o = (g.start + j * g.stride) % 4;
            row_at.push(block + o);
            block += (o + g.row).div_ceil(4) * 4;
        }
    }
    row_at
}

/// Decode a draw's image from its stream words.
pub fn unpack(h: &Header, rec: &Record, bytes: &[u8]) -> Option<Image> {
    if matches!(h.format, FORMAT_CMYK | FORMAT_CMYKA) {
        return None;
    }
    let g = h.geometry(rec)?;
    let empty = |plane| Some(Image { w: 0, h: 0, plane });
    // The header is the guest's, so what it names is checked against the bytes there are before any
    // row is laid out: a height of 2^32 - 1 with no data once reserved and walked that many rows.
    let words = h.image_words(rec)?;
    if words as u64 * 4 > bytes.len() as u64 + 3 {
        return None;
    }
    if h.w == 0 || h.h == 0 {
        return empty(match h.format {
            FORMAT_COLOUR_INDEX => Plane::Index(Vec::new()),
            FORMAT_STENCIL => Plane::Stencil(Vec::new()),
            FORMAT_DEPTH => Plane::Depth(Vec::new()),
            _ => Plane::Colour(Vec::new()),
        });
    }
    let (w, ht) = (h.w as usize, h.h as usize);
    let packed = element_bytes(h.ty).is_some_and(|e| e.1);
    let esize = element_bytes(h.ty).map_or(0, |e| e.0);
    let n = components(h.format)?;
    let row_at = row_offsets(&g, h.row_mode, ht);
    let swap = rec.swap_bytes;
    let int_plane = matches!(h.format, FORMAT_COLOUR_INDEX | FORMAT_STENCIL);
    let mut colour = Vec::new();
    let mut ints = Vec::new();
    let mut depth = Vec::new();
    for j in 0..ht {
        for i in 0..w {
            if g.bits {
                let bit = g.bit_skip + i;
                let byte = *bytes.get(row_at[j] + bit / 8)?;
                let v = if rec.lsb_first { byte >> (bit % 8) & 1 } else { byte >> (7 - bit % 8) & 1 };
                if int_plane {
                    ints.push(v as i64);
                } else if h.format == FORMAT_DEPTH {
                    depth.push(v as f32);
                } else {
                    colour.push(to_colour(h.format, &[v as f32; 4]));
                }
                continue;
            }
            let at = row_at[j] + i * g.p;
            if packed {
                let c = unpack_packed(h.ty, word_at(bytes, at, esize, swap)?);
                colour.push(if h.ty == TYPE_3_3_2 || h.format == FORMAT_RGB { [c[0], c[1], c[2], 1.0] } else { to_colour(h.format, &c) });
                continue;
            }
            if int_plane {
                ints.push(element(bytes, at, h.ty, swap, true)?.round() as i64);
                continue;
            }
            let mut c = [0.0f32; 4];
            for (k, slot) in c.iter_mut().enumerate().take(n) {
                *slot = element(bytes, at + k * esize, h.ty, swap, false)?;
            }
            if h.format == FORMAT_DEPTH {
                depth.push(c[0]);
            } else {
                colour.push(to_colour(h.format, &c));
            }
        }
    }
    Some(Image {
        w,
        h: ht,
        plane: match h.format {
            FORMAT_COLOUR_INDEX => Plane::Index(ints),
            FORMAT_STENCIL => Plane::Stencil(ints),
            FORMAT_DEPTH => Plane::Depth(depth),
            _ => Plane::Colour(colour),
        },
    })
}

/// The components read from a pixel of `format`, as red, green, blue and alpha.
fn to_colour(format: u32, c: &[f32; 4]) -> [f32; 4] {
    match format {
        FORMAT_RED => [c[0], 0.0, 0.0, 1.0],
        FORMAT_GREEN => [0.0, c[0], 0.0, 1.0],
        FORMAT_BLUE => [0.0, 0.0, c[0], 1.0],
        FORMAT_ALPHA => [0.0, 0.0, 0.0, c[0]],
        FORMAT_RGB => [c[0], c[1], c[2], 1.0],
        FORMAT_LUMINANCE => [c[0], c[0], c[0], 1.0],
        FORMAT_LUMINANCE_ALPHA => [c[0], c[0], c[0], c[1]],
        FORMAT_ABGR => [c[3], c[2], c[1], c[0]],
        _ => *c,
    }
}

/// The bytes of a packed row of `w` pixels and the stride between rows, under the pack record:
/// None for a format or type the packer does not know.
pub fn row_bytes(w: usize, format: u32, ty: u32, rec: &Record) -> Option<(usize, usize)> {
    let p = pixel_bytes(format, ty)?;
    let rl = if rec.row_length > 0 { rec.row_length as usize } else { w };
    let r = if ty == TYPE_BITMAP { rl.div_ceil(8) } else { rl * p };
    let mask = rec.mask();
    Some((r, (r + mask) & !mask))
}

/// The most bytes `pack` will build. A read's size is the guest's (the pack record's skips and a row length
/// are its pixel-store state), so it is bounded before anything is allocated; the largest bracket buffer
/// the host side takes is this size too.
pub const MAX_PACK_BYTES: u64 = 1 << 26;

/// The bytes `pack` builds for a `w` by `h` image, before it pads them to whole words: the leading skips,
/// the rows and the last row. None for a format or type the packer does not know, or for a size past what
/// 64 bits hold.
pub fn packed_len(w: usize, h: usize, format: u32, ty: u32, low: u32, rec: &Record) -> Option<u64> {
    if matches!(format, FORMAT_CMYK | FORMAT_CMYKA) {
        return None;
    }
    let p = pixel_bytes(format, ty)? as u64;
    components(format)?;
    let (r, s) = row_bytes(w, format, ty, rec)?;
    let (r, s) = (r as u64, s as u64);
    let skip = if ty == TYPE_BITMAP { rec.skip_pixels as u64 / 8 } else { rec.skip_pixels as u64 * p };
    let first = (low as u64).checked_add((rec.skip_rows as u64).checked_mul(s)?)?.checked_add(skip)?;
    first.checked_add((h.max(1) as u64 - 1).checked_mul(s)?)?.checked_add(r.max(1))
}

/// Encode an image back to the host's layout under a pack record: the bytes from the
/// destination's low two address bits on, padded to whole words. None for an image
/// that would take more than `MAX_PACK_BYTES`.
pub fn pack(img: &Image, format: u32, ty: u32, low: u32, rec: &Record) -> Option<Vec<u8>> {
    let len = packed_len(img.w, img.h, format, ty, low, rec).filter(|&n| n <= MAX_PACK_BYTES)?;
    let p = pixel_bytes(format, ty)?;
    let n = components(format)?;
    let bits = ty == TYPE_BITMAP;
    let (esize, packed) = element_bytes(ty).unwrap_or((0, false));
    let (r, s) = row_bytes(img.w, format, ty, rec)?;
    let first = low as usize + rec.skip_rows as usize * s + if bits { rec.skip_pixels as usize / 8 } else { rec.skip_pixels as usize * p };
    let mut out = vec![0u8; len as usize];
    let put = |out: &mut Vec<u8>, at: usize, n: usize, v: u32| {
        for k in 0..n {
            let b = if rec.swap_bytes { v >> (8 * k) } else { v >> (8 * (n - 1 - k)) } as u8;
            out[at + k] = b;
        }
    };
    for j in 0..img.h {
        for i in 0..img.w {
            let k = j * img.w + i;
            let at = first + j * s + if bits { 0 } else { i * p };
            if bits {
                let v = match &img.plane {
                    Plane::Index(v) | Plane::Stencil(v) => v[k] & 1 != 0,
                    Plane::Depth(d) => d[k] >= 0.5,
                    Plane::Colour(c) => c[k][0] >= 0.5,
                };
                let bit = (rec.skip_pixels as usize % 8) + i;
                let m = if rec.lsb_first { 1 << (bit % 8) } else { 0x80 >> (bit % 8) };
                if v {
                    out[first + j * s + bit / 8] |= m;
                }
                continue;
            }
            // The components in the format's order.
            let comps: Vec<f32> = match &img.plane {
                Plane::Colour(c) => {
                    let c = c[k];
                    match format {
                        FORMAT_RED => vec![c[0]],
                        FORMAT_GREEN => vec![c[1]],
                        FORMAT_BLUE => vec![c[2]],
                        FORMAT_ALPHA => vec![c[3]],
                        FORMAT_RGB => vec![c[0], c[1], c[2]],
                        FORMAT_RGBA => c.to_vec(),
                        FORMAT_ABGR => vec![c[3], c[2], c[1], c[0]],
                        // Luminance is the sum of red, green and blue (GL's rule).
                        FORMAT_LUMINANCE => vec![(c[0] + c[1] + c[2]).clamp(0.0, 1.0)],
                        _ => vec![(c[0] + c[1] + c[2]).clamp(0.0, 1.0), c[3]],
                    }
                }
                Plane::Depth(d) => vec![d[k]],
                Plane::Index(v) | Plane::Stencil(v) => vec![v[k] as f32],
            };
            if packed {
                let g = |c: f32, bits: u32| ((c.clamp(0.0, 1.0) * ((1u32 << bits) - 1) as f32 + 0.5) as u32) & ((1 << bits) - 1);
                let c = &comps;
                let a = c.get(3).copied().unwrap_or(1.0);
                let w = match ty {
                    TYPE_3_3_2 => g(c[0], 3) << 5 | g(c[1], 3) << 2 | g(c[2], 2),
                    TYPE_4_4_4_4 => g(c[0], 4) << 12 | g(c[1], 4) << 8 | g(c[2], 4) << 4 | g(a, 4),
                    TYPE_5_5_5_1 => g(c[0], 5) << 11 | g(c[1], 5) << 6 | g(c[2], 5) << 1 | g(a, 1),
                    TYPE_8_8_8_8 => g(c[0], 8) << 24 | g(c[1], 8) << 16 | g(c[2], 8) << 8 | g(a, 8),
                    _ => g(c[0], 10) << 22 | g(c[1], 10) << 12 | g(c[2], 10) << 2 | g(a, 2),
                };
                put(&mut out, at, esize, w);
                continue;
            }
            let int_plane = matches!(img.plane, Plane::Index(_) | Plane::Stencil(_));
            for (m, &v) in comps.iter().enumerate().take(n) {
                let w: u32 = match ty {
                    TYPE_FLOAT => v.to_bits(),
                    _ if int_plane => v as i64 as u32,
                    TYPE_UNSIGNED_BYTE => (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32,
                    TYPE_UNSIGNED_SHORT => (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u32,
                    TYPE_UNSIGNED_INT => (v.clamp(0.0, 1.0) as f64 * 4_294_967_295.0 + 0.5) as u32,
                    TYPE_BYTE => (((v.clamp(0.0, 1.0) * 255.0 - 1.0) / 2.0).round() as i32) as u32,
                    TYPE_SHORT => (((v.clamp(0.0, 1.0) * 65535.0 - 1.0) / 2.0).round() as i32) as u32,
                    _ => (((v.clamp(0.0, 1.0) as f64 * 4_294_967_295.0 - 1.0) / 2.0).round() as i64) as u32,
                };
                put(&mut out, at + m * esize, esize, w);
            }
        }
    }
    out.resize(out.len().div_ceil(4) * 4, 0);
    Some(out)
}

// ---- The planes ----

/// Where fragments land: the draw state's planes, with ownership resolved.
struct Canvas<'a> {
    store: &'a Store,
    ds: DrawState,
    planes: Planes<'a>,
    did: Option<WordArray<'a>>,
    pitch: usize,
}

impl<'a> Canvas<'a> {
    fn new(store: &'a Store, mut ds: DrawState) -> Canvas<'a> {
        // A pixel rectangle is not textured, and the model does not stipple it (see the module doc).
        ds.texture = None;
        ds.polygon_stipple = None;
        // Ownership reads the display-ID words; the planes a reader takes it makes current itself.
        if ds.ownership.is_some() {
            store.observe(DID_PLANE, ds.clip);
        }
        let cpu = store.cpu();
        let did = ds.ownership.is_some().then(|| cpu.array(DID_PLANE)).flatten();
        Canvas { store, planes: Planes::new(cpu, &ds), ds, did, pitch: cpu.width() as usize }
    }

    /// The plane index of window pixel (`x`, `y`), when it is inside the clip rectangle and owned.
    fn at(&self, x: i64, y: i64) -> Option<usize> {
        let (px, py) = (self.ds.origin[0] as i64 + x, self.ds.origin[1] as i64 + y);
        let c = &self.ds.clip;
        if px < c.x0 as i64 || px >= c.x1 as i64 || py < c.y0 as i64 || py >= c.y1 as i64 {
            return None;
        }
        let index = py as usize * self.pitch + px as usize;
        match &self.ds.ownership {
            None => Some(index),
            // SAFETY: the pixel is inside the clip rectangle, which is inside the screen.
            Some(o) => o.owns(ownership_plane(self.did.as_ref().map_or(0, |d| unsafe { d.load(index) }))).then_some(index),
        }
    }

    /// A fragment of 13-bit colour `src` and depth `z` at window pixel (`x`, `y`), through the
    /// operations after ownership. Whether it landed in the clip rectangle on a pixel the window owns.
    fn frag(&self, x: i64, y: i64, src: [u32; 4], z: u32) -> bool {
        let Some(index) = self.at(x, y) else { return false };
        match &self.ds.samples {
            None => self.planes.shade(&self.ds, index, src, z),
            // A pixel rectangle covers every sample of its pixel, at one depth.
            Some(ms) => self.planes.shade_samples(&self.ds, index, src, |_| z, (1u32 << ms.count) - 1),
        }
        true
    }

    /// A stencil image's pixel at window pixel (`x`, `y`): the value under the write mask, into the
    /// plane or every sample of the pixel.
    fn stencil(&self, x: i64, y: i64, value: u8) {
        let Some(index) = self.at(x, y) else { return };
        if self.ds.stencil_bits == 0 {
            return;
        }
        let mask = self.ds.stencil.write_mask;
        if self.ds.samples.is_some() {
            self.planes.set_stencil(&self.ds, index, value, mask);
        } else if let Some(a) = self.store.cpu().array(self.ds.stencil_word as usize) {
            // SAFETY: `at` found the index inside the clip rectangle, inside the screen.
            unsafe { a.store(index, ((a.load(index) as u8 & !mask) | (value & mask)) as u32) };
        }
    }
}

/// The kinds of fragment a `StoreOp::Frags` rectangle carries.
pub const FRAG_COLOUR: u8 = 0;
pub const FRAG_STENCIL: u8 = 1;

/// `StoreOp::Frags` on the CPU store. Three words a pixel: bit 31 of the first says a fragment is there,
/// then colour as red and green, blue and alpha (13 bits each) and the depth, or a stencil value in its low byte.
pub(in crate::dev::kona::back) fn frags_cpu(store: &Store, ds: &DrawState, x0: i64, y0: i64, w: usize, h: usize, kind: u8, data: &[u32]) -> u64 {
    let canvas = Canvas::new(store, *ds);
    let mut fragments = 0;
    for j in 0..h {
        for i in 0..w {
            let d = &data[3 * (j * w + i)..3 * (j * w + i) + 3];
            if d[0] >> 31 == 0 {
                continue;
            }
            let (x, y) = (x0 + i as i64, y0 + j as i64);
            if kind == FRAG_STENCIL {
                canvas.stencil(x, y, d[0] as u8);
            } else {
                let src = [d[0] & 0x1fff, d[0] >> 13 & 0x1fff, d[1] & 0x1fff, d[1] >> 13 & 0x1fff];
                fragments += canvas.frag(x, y, src, d[2]) as u64;
            }
        }
    }
    fragments
}

/// Fragments being gathered into the one rectangle `StoreOp::Frags` takes.
struct Frags {
    x0: i64,
    y0: i64,
    w: usize,
    h: usize,
    kind: u8,
    data: Vec<u32>,
}

impl Frags {
    /// A rectangle of window pixels from (`x0`, `y0`), cut to what the clip rectangle can reach, or
    /// None when nothing of it can land.
    fn new(canvas: &Canvas<'_>, kind: u8, (xa, xb): (i64, i64), (ya, yb): (i64, i64)) -> Option<Frags> {
        let (c, o) = (&canvas.ds.clip, canvas.ds.origin);
        let (x0, x1) = (xa.max(c.x0 as i64 - o[0] as i64), xb.min(c.x1 as i64 - o[0] as i64));
        let (y0, y1) = (ya.max(c.y0 as i64 - o[1] as i64), yb.min(c.y1 as i64 - o[1] as i64));
        (x0 < x1 && y0 < y1).then(|| {
            let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
            Frags { x0, y0, w, h, kind, data: vec![0; 3 * w * h] }
        })
    }

    /// The window pixels the rectangle holds, as (x, y) half-open ranges.
    fn bounds(&self) -> ((i64, i64), (i64, i64)) {
        ((self.x0, self.x0 + self.w as i64), (self.y0, self.y0 + self.h as i64))
    }

    fn put(&mut self, x: i64, y: i64, words: [u32; 3]) {
        if x < self.x0 || y < self.y0 || x >= self.x0 + self.w as i64 || y >= self.y0 + self.h as i64 {
            return;
        }
        let k = 3 * ((y - self.y0) as usize * self.w + (x - self.x0) as usize);
        self.data[k..k + 3].copy_from_slice(&words);
    }

    /// A colour fragment: `colour` in 0 to 1 and the depth.
    fn colour(&mut self, x: i64, y: i64, colour: [f32; 4], z: u32) {
        let s = colour.map(|v| colour13(v) as u32);
        self.put(x, y, [1 << 31 | s[0] | s[1] << 13, s[2] | s[3] << 13, z]);
    }

    fn stencil(&mut self, x: i64, y: i64, value: u8) {
        self.put(x, y, [1 << 31 | value as u32, 0, 0]);
    }

    /// Hand them to the store; the fragments that landed.
    fn apply(self, canvas: &Canvas<'_>) -> u64 {
        canvas.store.apply(StoreOp::Frags { ds: &canvas.ds, x0: self.x0, y0: self.y0, w: self.w, h: self.h, kind: self.kind, data: &self.data }).fragments
    }
}

/// A plane word `0xAARRGGBB` as red, green, blue and alpha in 0 to 1, at the word's own eight bits.
fn components8(w: u32) -> [f32; 4] {
    [w >> 16 & 0xff, w >> 8 & 0xff, w & 0xff, w >> 24 & 0xff].map(|v| v as f32 / 255.0)
}

/// The colour word a read or accumulation takes its pixels from; a 12-bit window's buffer number.
fn read_word(gl: &Gl, ds: &DrawState) -> Option<usize> {
    let l = gl.layout.as_ref()?;
    let mask = gl.pix.read.unwrap_or(if gl.double { 2 } else { 1 });
    let shown = if gl.double { gl.shown as u32 } else { 0 };
    let side = if mask & 1 != 0 { shown } else { 1 - shown };
    if ds.colour_wide {
        return (wide::words(side as usize).end <= (l.colour.end - l.colour.start) as usize).then_some(side as usize);
    }
    let word = l.colour.start + side;
    (word < l.colour.end).then_some(word as usize)
}

/// A 12-bit window's pixel components as fragment colours in 0 to 1, from its stored 12 bits.
fn components12(rgba: [u16; 4]) -> [f32; 4] {
    rgba.map(|c| wide::to_fragment(c) as f32 / FULL as f32)
}

impl Pixels {
    /// The transfer stages for a colour.
    fn colour(&self, mut c: [f32; 4]) -> [f32; 4] {
        if self.suspended {
            return c;
        }
        for k in 0..4 {
            c[k] = (c[k] * self.scale[k] + self.bias[k]).clamp(0.0, 1.0);
        }
        if self.map_colour {
            for k in 0..4 {
                if let Some(m) = self.maps.get(&(MAP_RED_TO_RED + k as u32)) {
                    c[k] = m.at(c[k]);
                }
            }
        }
        c
    }

    fn depth(&self, d: f32) -> f32 {
        if self.suspended { d } else { (d * self.depth_scale + self.depth_bias).clamp(0.0, 1.0) }
    }

    /// An index or stencil value through the shift, offset and (for the maps' flags) the table.
    fn integer(&self, v: i64, map: u32, mapped: bool) -> i64 {
        if self.suspended {
            return v;
        }
        let s = self.index_shift;
        let v = (if s >= 0 { v << s.min(40) } else { v >> (-s).min(40) }) + self.index_offset as i64;
        match self.maps.get(&map) {
            Some(m) if mapped => m.index(v),
            _ => v,
        }
    }

    fn index_colour(&self, i: i64, c: &mut Counts) -> [f32; 4] {
        let m: Vec<_> = (0..4).map(|k| self.maps.get(&(MAP_INDEX_TO_RED + k))).collect();
        if m.iter().all(|m| m.is_some()) && self.map_colour {
            let v = |k: usize| m[k].map_or(0.0, |m| m.index(i) as f32 / if m.max > 0.0 { m.max } else { 1.0 });
            return [v(0), v(1), v(2), v(3)];
        }
        c.index_without_map += 1;
        let g = (i & 0xff) as f32 / 255.0;
        [g, g, g, 1.0]
    }
}

/// Fragments for `img` with its lower-left pixel at the raster position, zoomed.
fn emit(gl: &Gl, c: &mut Counts, canvas: &Canvas<'_>, img: &Image) {
    let p = &gl.pix;
    let pos = p.pos;
    let (rx, ry) = (pos.x.floor() as i64, pos.y.floor() as i64);
    let [zx, zy] = p.zoom;
    // A zoom that is not a number draws nothing, as the old model refused it.
    if !zx.is_finite() || !zy.is_finite() {
        c.refused += 1;
        return;
    }
    let span = |origin: i64, i: usize, z: f32| {
        let (a, b) = ((origin as f32 + i as f32 * z).floor() as i64, (origin as f32 + (i + 1) as f32 * z).floor() as i64);
        (a.min(b), a.max(b))
    };
    let (rc, rz) = (pos.colour, pos.z);
    let index_window = gl.ci.is_some();
    // The destination: the union of the zoomed pixels' spans, cut to the clip rectangle.
    let extent = |origin: i64, n: usize, z: f32| {
        let ends = (0..n).map(|i| span(origin, i, z));
        (ends.clone().map(|e| e.0).min().unwrap_or(0), ends.map(|e| e.1).max().unwrap_or(0))
    };
    let kind = if matches!(img.plane, Plane::Stencil(_)) { FRAG_STENCIL } else { FRAG_COLOUR };
    if let Some(mut frags) = Frags::new(canvas, kind, extent(rx, img.w, zx), extent(ry, img.h, zy)) {
        let (bx, by) = frags.bounds();
        for j in 0..img.h {
            let (y0, y1) = span(ry, j, zy);
            let (y0, y1) = (y0.max(by.0), y1.min(by.1));
            for i in 0..img.w {
                let (x0, x1) = span(rx, i, zx);
                let (x0, x1) = (x0.max(bx.0), x1.min(bx.1));
                let k = j * img.w + i;
                for y in y0..y1.max(y0) {
                    for x in x0..x1.max(x0) {
                        match &img.plane {
                            Plane::Colour(col) => frags.colour(x, y, p.colour(col[k]), rz),
                            Plane::Index(v) => {
                                let i = p.integer(v[k], MAP_INDEX_TO_INDEX, p.map_colour);
                                // A colour-index window keeps the index in its colour word, as the
                                // index draws do.
                                let col = if index_window { Gl::word_colour(gl.index_word_of(i)) } else { p.index_colour(i, c) };
                                frags.colour(x, y, col, rz)
                            }
                            Plane::Depth(d) => frags.colour(x, y, rc, depth32(p.depth(d[k]))),
                            Plane::Stencil(v) => frags.stencil(x, y, p.integer(v[k], MAP_STENCIL_TO_STENCIL, p.map_stencil) as u32 as u8),
                        }
                    }
                }
            }
        }
        c.fragments += frags.apply(canvas);
    }
    note_unapplied_stages(p, c);
}

fn note_unapplied_stages(p: &Pixels, c: &mut Counts) {
    if p.post[..4] != [1.0; 4] || p.post[4..8] != [0.0; 4] || p.post[8..12] != [1.0; 4] || p.post[12..] != [0.0; 4] {
        c.post_stages_ignored += 1;
    }
}

/// The most pixels a read or copy rectangle may name: the largest drawable, 4096 by 4096. The
/// rectangle's size is the guest's (32 bits each way), and what lies outside the window reads zero
/// but is still built, so it is bounded before anything is allocated; `pack` refuses a larger
/// answer anyway (`MAX_PACK_BYTES`).
pub const MAX_CAPTURE_PIXELS: u64 = 1 << 24;

/// The zeros a read the model cannot answer gets: the return page after its first eight bytes, as
/// the old device wrote them.
const REFUSED_READ_REPLY: usize = 0x4000 - 8;

/// The rectangle of the read buffer, as an image of `kind`. Pixels outside the window read zero.
/// None for a rectangle of more than `MAX_CAPTURE_PIXELS`.
/// A read of a 12-bit window's colour, each component from its 12 stored bits.
fn capture_wide(gl: &Gl, canvas: &Canvas<'_>, x: i32, y: i32, w: usize, h: usize) -> Image {
    let ds = &canvas.ds;
    let (cpu, base, buffer) = (canvas.store.cpu(), ds.colour_base as usize, read_word(gl, ds));
    if let Some(b) = buffer {
        wide::words(b).for_each(|k| canvas.store.observe(base + k, ds.clip));
    }
    let mut col = Vec::with_capacity(w * h);
    for j in 0..h {
        for i in 0..w {
            col.push(match (canvas.at(x as i64 + i as i64, y as i64 + j as i64), buffer) {
                // SAFETY: `at` found the index inside the clip rectangle, inside the screen.
                (Some(a), Some(b)) => components12(unsafe { wide::load_at(cpu, base, b, a) }),
                _ => [0.0; 4],
            });
        }
    }
    Image { w, h, plane: Plane::Colour(col) }
}

fn capture(gl: &Gl, canvas: &Canvas<'_>, x: i32, y: i32, w: usize, h: usize, kind: u32) -> Option<Image> {
    if w as u64 * h as u64 > MAX_CAPTURE_PIXELS {
        return None;
    }
    let ds = &canvas.ds;
    if kind == COPY_COLOUR && ds.colour_wide {
        return Some(capture_wide(gl, canvas, x, y, w, h));
    }
    // A multisampled window's depth and stencil are in its samples; a read takes the first.
    if let Some(ms) = &ds.samples {
        for (first, n) in [ms.depth, ms.stencil] {
            (first..first + n).for_each(|w| canvas.store.observe(w as usize, ds.clip));
        }
    }
    // Whatever is read lies inside the window's clip rectangle (`Canvas::at`).
    let words = |word: usize| {
        canvas.store.observe(word, ds.clip);
        canvas.store.cpu().array(word)
    };
    let colour = (kind == COPY_COLOUR).then(|| read_word(gl, ds).and_then(&words)).flatten();
    let plain = ds.samples.is_none();
    let depth = (kind == COPY_DEPTH && ds.depth_bits != 0 && plain).then(|| words(ds.depth_word as usize)).flatten();
    let stencil = (kind == COPY_STENCIL && ds.stencil_bits != 0 && plain).then(|| words(ds.stencil_word as usize)).flatten();
    let mut col = Vec::new();
    let mut ints = Vec::new();
    let mut zs = Vec::new();
    for j in 0..h {
        for i in 0..w {
            let at = canvas.at(x as i64 + i as i64, y as i64 + j as i64);
            // Each load below is of a pixel `at` found inside the clip rectangle, inside the screen.
            match kind {
                COPY_COLOUR => col.push(match (at, &colour) {
                    // SAFETY: `a` is inside the clip rectangle, inside the screen.
                    (Some(a), Some(arr)) => components8(unsafe { arr.load(a) }),
                    _ => [0.0; 4],
                }),
                COPY_DEPTH => zs.push(match (at, &depth) {
                    // SAFETY: as above.
                    (Some(a), Some(arr)) => (unsafe { arr.load(a) }) as f32 / 4_294_967_040.0,
                    // A multisampled window's depth is in its samples: a read takes the first.
                    (Some(a), None) => canvas.planes.sample_depth(ds, a).map_or(0.0, |z| z as f32 / 4_294_967_040.0),
                    _ => 0.0,
                }),
                _ => ints.push(match (at, &stencil) {
                    // SAFETY: as above.
                    (Some(a), Some(arr)) => (unsafe { arr.load(a) }) as i64 & 0xff,
                    (Some(a), None) => canvas.planes.sample_stencil(a).map_or(0, |v| v as i64),
                    _ => 0,
                }),
            }
        }
    }
    Some(Image { w, h, plane: match kind { COPY_COLOUR => Plane::Colour(col), COPY_DEPTH => Plane::Depth(zs), _ => Plane::Stencil(ints) } })
}

/// The indices a colour-index window's colour words hold, back from the components `components8`
/// took them as (eight bits to a component), before any transfer stage.
fn indices(col: &[[f32; 4]], shift: u32) -> impl Iterator<Item = i64> + '_ {
    let width = if shift == 4 { 0xfff } else { 0xff };
    let byte = |v: f32| (v * 255.0 + 0.5) as u32;
    col.iter().map(move |&[r, g, b, _]| ((byte(r) << 16 | byte(g) << 8 | byte(b)) >> shift & width) as i64)
}

/// The pixels of a read, after the transfer stages. A colour-index read takes the indices a
/// colour-index window keeps in its colour words (`Gl::ci`: the index sits at the window's shift,
/// to its width, as `Gl::index_word` writes it); in a window of colours it has nothing to read and
/// is refused, counted.
fn read_image(gl: &Gl, c: &mut Counts, canvas: &Canvas<'_>, [x, y, w, h]: [u32; 4], format: u32) -> Option<Image> {
    let kind = match format {
        FORMAT_DEPTH => COPY_DEPTH,
        FORMAT_STENCIL => COPY_STENCIL,
        _ => COPY_COLOUR,
    };
    let shift = match (format, gl.ci) {
        (FORMAT_COLOUR_INDEX, None) => {
            c.refused += 1;
            return None;
        }
        (FORMAT_COLOUR_INDEX, ci) => ci,
        _ => None,
    };
    let Some(mut img) = capture(gl, canvas, x as i32, y as i32, w as usize, h as usize, kind) else {
        c.refused += 1;
        return None;
    };
    let p = &gl.pix;
    match &mut img.plane {
        Plane::Colour(col) => match shift {
            None => col.iter_mut().for_each(|v| *v = p.colour(*v)),
            Some(shift) => {
                let ints = indices(col, shift).map(|i| p.integer(i, MAP_INDEX_TO_INDEX, p.map_colour)).collect();
                img.plane = Plane::Index(ints);
            }
        },
        Plane::Depth(d) => d.iter_mut().for_each(|v| *v = p.depth(*v)),
        Plane::Stencil(v) => v.iter_mut().for_each(|v| *v = p.integer(*v, MAP_STENCIL_TO_STENCIL, p.map_stencil)),
        Plane::Index(_) => {}
    }
    Some(img)
}

/// A read that goes by DMA: the select-feed bracket the kernel opened holds its destination, so the
/// bytes are packed in the layout the caller's buffer takes, the whole pack record applied, and
/// delivered by the bracket's finish. The row stride, the row count and the bytes, or None for a
/// read the model cannot build (counted).
///
/// Which side lays the rows out on this route is inferred. The reply of a read that is within the return
/// page is laid out by the client (see `plane_command`); the bracket's descriptor, by contrast,
/// names the buffer's whole byte count, one line of it, as the texel read-back's descriptor does,
/// and nothing sits between the board and the caller's memory, so the board writes the finished
/// layout. The destination's byte offset is not led by pad bytes: the descriptor carries the
/// byte address.
pub fn read_dma(gl: &Gl, c: &mut Counts, env: &Env<'_>, a: &[u32]) -> Option<(usize, u32, Vec<u8>)> {
    let &[x, y, w, h, format, ty, _low] = a else {
        c.refused += 1;
        return None;
    };
    c.reads += 1;
    c.read_by_dma += 1;
    let canvas = Canvas::new(env.store, env.ds);
    let img = read_image(gl, c, &canvas, [x, y, w, h], format)?;
    let (_, stride) = row_bytes(img.w, format, ty, &gl.pix.pack)?;
    let Some(bytes) = pack(&img, format, ty, 0, &gl.pix.pack) else {
        c.refused += 1;
        return None;
    };
    Some((stride, img.h as u32, bytes))
}

/// What a plane-touching token needs of the board around it.
pub struct Env<'a> {
    pub store: &'a Store,
    pub ds: DrawState,
}

/// What a token answered.
#[derive(Debug, PartialEq)]
pub enum Out {
    Nothing,
    /// Bytes for the return page, at offset 8.
    Reply(Vec<u8>),
}

/// The words a draw, bitmap or map token asks the stream for after its framed words; None for
/// a token that carries none. Maps load the values the header names; a draw's image is sized from
/// the unpack record in force, and a draw announced by DMA has none in the stream.
pub fn run_words(gl: &Gl, selector: u32, a: &[u32]) -> Option<u32> {
    match selector {
        LOAD_PIXEL_MAP_FLOAT_VALUES | LOAD_PIXEL_MAP_UNSIGNED_32_BIT_VALUES | LOAD_PIXEL_MAP_UNSIGNED_16_BIT_VALUES => a.get(1).copied().map(|n| n.min(MAP_LIMIT)),
        DRAW_PIXEL_RECTANGLE_FROM_HOST_DATA => {
            let h = Header::parse(a)?;
            Some(if h.dma { 0 } else { h.image_words(&gl.pix.unpack_in_force()).unwrap_or(0) })
        }
        // The small bitmap's word count includes the byte count, which is in the framed words.
        DRAW_BITMAP_FROM_DISPLAY_LIST if a.len() == 8 => Some(a[6].saturating_sub(1)),
        DRAW_BITMAP => {
            let h = large_bitmap(a)?;
            Some(if h.dma { 0 } else { h.image_words(&gl.pix.unpack_in_force()).unwrap_or(0) })
        }
        _ => None,
    }
}

/// The large bitmap's header: width, height, byte offset, DMA flag, row mode, then four floats.
pub fn large_bitmap(a: &[u32]) -> Option<Header> {
    let a: &[u32; 9] = a.get(..9)?.try_into().ok()?;
    Some(Header { w: a[0], h: a[1], format: FORMAT_COLOUR_INDEX, ty: TYPE_BITMAP, offset: a[2] & 3, dma: a[3] != 0, row_mode: a[4], column: 0 })
}

/// A plane-touching token with no data run: copy, read, accumulate and the queries.
pub fn plane_command(gl: &mut Gl, c: &mut Counts, env: &Env<'_>, selector: u32, a: &[u32]) -> Out {
    let canvas = Canvas::new(env.store, env.ds);
    match (selector, a) {
        (COPY_PIXEL_RECTANGLE_WITHIN_FRAME_BUFFER, &[x, y, w, h, _offset, kind, _overlap]) => {
            c.copies += 1;
            if !gl.pix.pos.valid {
                c.invalid_position += 1;
                return Out::Nothing;
            }
            let Some(mut img) = capture(gl, &canvas, x as i32, y as i32, w as usize, h as usize, kind) else {
                c.refused += 1;
                return Out::Nothing;
            };
            // In a colour-index window the colour words are indices: they copy as indices, through
            // the index shift, offset and map, not as colours through the colour stages.
            if let (Some(shift), Plane::Colour(col)) = (gl.ci, &img.plane) {
                img.plane = Plane::Index(indices(col, shift).collect());
            }
            emit(gl, c, &canvas, &img);
            Out::Nothing
        }
        (READ_PIXEL_RECTANGLE_BACK_TO_HOST, &[x, y, w, h, format, ty, low]) => {
            c.reads += 1;
            // A read the model cannot answer is answered with zeros the size of the return
            // page's data, so the client that polls for the reply does not hang.
            let zeros = || Out::Reply(vec![0; REFUSED_READ_REPLY]);
            // The low bits are the destination's byte offset in a word: 0 to 3. An empty rectangle has
            // nothing to read.
            if w as u64 * h as u64 > MAX_CAPTURE_PIXELS || w == 0 || h == 0 || low > 3 {
                c.refused += 1;
                return zeros();
            }
            let Some(img) = read_image(gl, c, &canvas, [x, y, w, h], format) else {
                return zeros();
            };
            // The client library lays the rows out itself: it takes the reply as rows of the
            // width's own bytes and applies the alignment, row length and skips as it copies them
            // to the caller's buffer (inferred from the client: a 13 by 5 RED/UNSIGNED_BYTE read is
            // right under alignment 1 and arrives padded twice under 4; row length and skips
            // misplace the rows the same way). So the reply is packed without them. Byte swapping
            // and bit order stay the board's, which the client's swapped reads show.
            let rec = Record { alignment: 1, row_length: 0, skip_rows: 0, skip_pixels: 0, ..gl.pix.pack };
            let Some(bytes) = pack(&img, format, ty, low & 3, &rec) else {
                c.refused += 1;
                return zeros();
            };
            if bytes.len() > READ_REPLY_LIMIT {
                c.read_no_buffer += 1;
                return zeros();
            }
            Out::Reply(bytes)
        }
        (ACCUMULATION_BUFFER_OPERATION, &[op, value]) => {
            c.accumulations += 1;
            accumulate(gl, c, env.store, &canvas.ds, op, f(value));
            Out::Nothing
        }
        (ASK_WHETHER_COPY_SOURCE_OVERLAPS_ITS_DESTINATION | ASK_WHETHER_CONVOLUTION_COPY_OVERLAPS, &[x, y, w, h]) => {
            c.queries += 1;
            let p = &gl.pix;
            let (dx, dy) = (p.pos.x.floor() as i64, p.pos.y.floor() as i64);
            let (sx, sy) = (x as i32 as i64, y as i32 as i64);
            let (zw, zh) = ((w as f32 * p.zoom[0].abs()) as i64, (h as f32 * p.zoom[1].abs()) as i64);
            let meets = sx < dx + zw && dx < sx + w as i64 && sy < dy + zh && dy < sy + h as i64;
            let mut reply = vec![0u8; if selector == ASK_WHETHER_CONVOLUTION_COPY_OVERLAPS { 40 } else { 4 }];
            reply[..4].copy_from_slice(&(if meets { OVERLAP_BIT } else { 0 }).to_be_bytes());
            Out::Reply(reply)
        }
        (RESOLVE_WHETHER_PIXEL_FORMAT_IS_SINGLE_COMPONENT, &[..]) => {
            c.queries += 1;
            Out::Reply(vec![0; 4])
        }
        _ => {
            c.refused += 1;
            Out::Nothing
        }
    }
}

/// Each byte as the 8-bit colour the 13-bit fragment path stores for it, by the path's own arithmetic.
fn byte_colours() -> &'static [u32; 256] {
    static T: OnceLock<[u32; 256]> = OnceLock::new();
    T.get_or_init(|| std::array::from_fn(|b| to8(byte_colours13()[b])))
}

/// Each byte's 12-bit component in a 12-bit window, as the general path makes it.
fn byte_colours12() -> &'static [u16; 256] {
    static T: OnceLock<[u16; 256]> = OnceLock::new();
    T.get_or_init(|| std::array::from_fn(|b| wide::from_fragment(byte_colours13()[b])))
}

/// Each byte's 13-bit fragment component, as the general path makes it.
fn byte_colours13() -> &'static [u32; 256] {
    static T: OnceLock<[u32; 256]> = OnceLock::new();
    T.get_or_init(|| std::array::from_fn(|b| colour13(b as f32 / 255.0) as u32))
}

/// A byte RGBA or RGB draw checked to need nothing between the bytes and the colour words.
struct Plain<'a> {
    /// Bytes a pixel (4 or 3) and where each image row starts in the draw's bytes.
    pixel: usize,
    rows: Vec<usize>,
    /// The raster position and the window pixels that land, as half-open ranges.
    origin: (i64, i64),
    x: (i64, i64),
    y: (i64, i64),
    colour: Vec<WordArray<'a>>,
    /// A 12-bit window's colour words, and the buffer numbers drawn (`colour` is empty then).
    wide: Option<(wide::Arrays<'a>, Vec<usize>)>,
    pitch: usize,
    window: [i32; 2],
    /// Blended over the stored pixel by source alpha (SRC_ALPHA, ONE_MINUS_SRC_ALPHA, add).
    over: bool,
}

/// The plan for a draw of unzoomed RGBA or RGB bytes through no fragment operation but a blend by
/// source alpha, or None for any other draw. Everything the general path would refuse or do differently returns None.
fn plain_plan<'a>(gl: &Gl, env: &Env<'a>, h: &Header, rec: &Record, bytes: &[u8]) -> Result<Plain<'a>, Miss> {
    let (p, ds) = (&gl.pix, &env.ds);
    // The GPU arm keeps its planes on the device and takes the fragments through `StoreOp::Frags`.
    if env.store.is_gpu() {
        return Err(Miss::GpuStore);
    }
    let pixel = match (h.format, h.ty) {
        (FORMAT_RGBA, TYPE_UNSIGNED_BYTE) => 4,
        (FORMAT_RGB, TYPE_UNSIGNED_BYTE) => 3,
        _ => return Err(Miss::Format),
    };
    let b = &ds.blend;
    let over = b.enabled && (b.src, b.dst, b.eq) == (BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha, BlendEq::Add);
    let fragment_ops = ds.ownership.is_some() || ds.samples.is_some() || ds.alpha.enabled || (ds.stencil.enabled && ds.stencil_bits != 0) || ds.depth_test || (b.enabled && !over) || ds.logic.is_some() || ds.colour_mask != [true; 4];
    let identity = p.suspended || (!p.map_colour && p.scale == [1.0; 4] && p.bias == [0.0; 4]);
    let miss = [(ds.colour_wide && over, Miss::Wide), (fragment_ops, Miss::Fragment), (!identity, Miss::Transfer), (p.zoom != [1.0; 2], Miss::Zoom), (!p.pos.valid, Miss::Position)];
    if let Some(&(_, m)) = miss.iter().find(|m| m.0) {
        return Err(m);
    }
    if h.w == 0 || h.h == 0 || h.w > 1 << 22 || h.h > 1 << 22 {
        return Err(Miss::Data);
    }
    let (px, py) = (p.pos.x + h.column as f32 * p.zoom[0], p.pos.y);
    // Within f32's exact integers, so the general path's span arithmetic agrees; false for NaN.
    if !(px.abs() < 1048576.0 && py.abs() < 1048576.0) {
        return Err(Miss::Position);
    }
    let (rx, ry) = (px.floor() as i64, py.floor() as i64);
    let g = h.geometry(rec).ok_or(Miss::Data)?;
    if h.image_words(rec).ok_or(Miss::Data)? as u64 * 4 > bytes.len() as u64 + 3 {
        return Err(Miss::Data);
    }
    let (w, ht) = (h.w as usize, h.h as usize);
    let rows = row_offsets(&g, h.row_mode, ht);
    // Every byte the general path would read is there, else it refuses the draw.
    if rows[ht - 1] + w * pixel > bytes.len() {
        return Err(Miss::Data);
    }
    let cpu = env.store.cpu();
    let (pitch, c, o) = (cpu.width() as usize, &ds.clip, ds.origin);
    if c.x0 < 0 || c.y0 < 0 || c.x1 as i64 > pitch as i64 || c.y1 as i64 > cpu.height() as i64 {
        return Err(Miss::Clip);
    }
    let big = |a: &WordArray<'_>| a.len() >= pitch * cpu.height() as usize;
    let (colour, wide) = if ds.colour_wide {
        let words = wide::resolve(cpu, ds.colour_base as usize);
        let buffers: Vec<usize> = ds.colour[..ds.colours as usize].iter().map(|&b| b as usize).collect();
        let whole = buffers.iter().all(|&b| wide::words(b).all(|k| words[k].as_ref().is_some_and(big)));
        (Vec::new(), whole.then_some((words, buffers)).ok_or(Miss::Colour)?.into())
    } else {
        (ds.colour[..ds.colours as usize].iter().map(|&w| cpu.array(w as usize).filter(big)).collect::<Option<Vec<_>>>().ok_or(Miss::Colour)?, None)
    };
    let x = (rx.max(c.x0 as i64 - o[0] as i64), (rx + w as i64).min(c.x1 as i64 - o[0] as i64));
    let y = (ry.max(c.y0 as i64 - o[1] as i64), (ry + ht as i64).min(c.y1 as i64 - o[1] as i64));
    Ok(Plain { pixel, rows, origin: (rx, ry), x, y, colour, wide, pitch, window: o, over })
}

/// The draw and state behind the first refusal for `m`, for the shell's trace: lines under the 96 bytes a note holds.
fn miss_note(m: Miss, gl: &Gl, env: &Env<'_>, h: &Header) -> Vec<String> {
    let (p, ds, b) = (&gl.pix, &env.ds, &env.ds.blend);
    let bit = |v: bool| v as u8;
    let mask: String = ds.colour_mask.iter().map(|&c| if c { '1' } else { '0' }).collect();
    vec![
        format!("glDrawPixels slow ({m:?}): {}x{} fmt {:#x} ty {:#x} zoom {} {} pos {} gpu {}", h.w, h.h, h.format, h.ty, p.zoom[0], p.zoom[1], bit(p.pos.valid), bit(env.store.is_gpu())),
        format!("({m:?}) blend {} {:?} {:?} {:?}", bit(b.enabled), b.src, b.dst, b.eq),
        format!("({m:?}) blend constant {:#x} {:#x} {:#x} {:#x}", b.constant[0], b.constant[1], b.constant[2], b.constant[3]),
        format!(
            "({m:?}) mask {mask} alpha {} stencil {} depth {} own {} ms {} logic {:?}",
            bit(ds.alpha.enabled), bit(ds.stencil.enabled && ds.stencil_bits != 0), bit(ds.depth_test), bit(ds.ownership.is_some()), bit(ds.samples.is_some()), ds.logic
        ),
        format!(
            "({m:?}) scale {:.3} {:.3} {:.3} {:.3} bias {:.3} {:.3} {:.3} {:.3} map {} susp {}",
            p.scale[0], p.scale[1], p.scale[2], p.scale[3], p.bias[0], p.bias[1], p.bias[2], p.bias[3], bit(p.map_colour), bit(p.suspended)
        ),
    ]
}

/// Store the rows of a plain draw; the pixels that landed.
fn plain_store(plan: &Plain<'_>, bytes: &[u8]) -> u64 {
    let (n, rows) = ((plan.x.1 - plan.x.0).max(0) as u64, (plan.y.1 - plan.y.0).max(0) as u64);
    if n * rows == 0 {
        return 0;
    }
    let lut = byte_colours();
    let lut12 = byte_colours12();
    for y in plan.y.0..plan.y.1 {
        let from = plan.rows[(y - plan.origin.1) as usize] + (plan.x.0 - plan.origin.0) as usize * plan.pixel;
        let src = &bytes[from..from + n as usize * plan.pixel];
        let at = (plan.window[1] as i64 + y) as usize * plan.pitch + (plan.window[0] as i64 + plan.x.0) as usize;
        if let Some((words, buffers)) = &plan.wide {
            for &b in buffers {
                let buffer = wide::Reader::new(words, b);
                for (k, q) in src.chunks_exact(plan.pixel).enumerate() {
                    let a = if plan.pixel == 4 { lut12[q[3] as usize] } else { lut12[255] };
                    // SAFETY: the plan keeps the pixel inside the clip rectangle, and `whole` the words allocated.
                    unsafe { buffer.put(at + k, [lut12[q[0] as usize], lut12[q[1] as usize], lut12[q[2] as usize], a]) };
                }
            }
            continue;
        }
        for a in &plan.colour {
            if plan.over {
                over_row(a, at, src, plan.pixel);
            } else if plan.pixel == 4 {
                src.chunks_exact(4).enumerate().for_each(|(k, q)| store_word(a, at + k, lut[q[3] as usize], q, lut));
            } else {
                src.chunks_exact(3).enumerate().for_each(|(k, q)| store_word(a, at + k, lut[255], q, lut));
            }
        }
    }
    n * rows
}

/// A row of byte pixels blended over the stored ones by source alpha, through the general path's own arithmetic:
/// its byte-to-13-bit and 13-to-8-bit conversions come from tables of the same functions.
fn over_row(a: &WordArray<'_>, at: usize, src: &[u8], pixel: usize) {
    // A stored byte's 13-bit component, as unpack_colour gives it.
    static STORED: OnceLock<[u32; 256]> = OnceLock::new();
    static TO8: OnceLock<Vec<u32>> = OnceLock::new();
    let (l, d13) = (byte_colours13(), STORED.get_or_init(|| std::array::from_fn(|v| (v as u32 * FULL + 127) / 255)));
    let t8 = TO8.get_or_init(|| (0..=FULL).map(to8).collect());
    for (k, q) in src.chunks_exact(pixel).enumerate() {
        let s = [l[q[0] as usize], l[q[1] as usize], l[q[2] as usize], l[if pixel == 4 { q[3] } else { 255 } as usize]];
        // SAFETY: the plan keeps the pixel inside the clip rectangle, inside the screen the array covers.
        let old = unsafe { a.load(at + k) };
        let d = [d13[(old >> 16 & 0xff) as usize], d13[(old >> 8 & 0xff) as usize], d13[(old & 0xff) as usize], d13[(old >> 24) as usize]];
        let c = blend_add(s, d, BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha, [0; 4]);
        let word = t8[c[3] as usize] << 24 | t8[c[0] as usize] << 16 | t8[c[1] as usize] << 8 | t8[c[2] as usize];
        // SAFETY: as above.
        unsafe { a.store(at + k, word) };
    }
}

#[inline(always)]
fn store_word(a: &WordArray<'_>, index: usize, alpha: u32, q: &[u8], lut: &[u32; 256]) {
    let word = alpha << 24 | lut[q[0] as usize] << 16 | lut[q[1] as usize] << 8 | lut[q[2] as usize];
    // SAFETY: the plan keeps the pixel inside the clip rectangle, inside the screen the array covers.
    unsafe { a.store(index, word) };
}

/// A draw's header and its image words (or, for a DMA draw, the bytes the packet carried).
pub fn draw(gl: &mut Gl, c: &mut Counts, env: &Env<'_>, hdr: &[u32; 8], bytes: &[u8]) {
    c.draws += 1;
    let Some(h) = Header::parse(hdr) else { return };
    let rec = gl.pix.unpack_in_force();
    match plain_plan(gl, env, &h, &rec, bytes) {
        Ok(plan) => {
            c.fragments += plain_store(&plan, bytes);
            note_unapplied_stages(&gl.pix, c);
            return;
        }
        Err(m) if c.misses & 1 << m as u32 == 0 => {
            c.misses |= 1 << m as u32;
            c.notes.extend(miss_note(m, gl, env, &h));
        }
        Err(_) => {}
    }
    let Some(img) = unpack(&h, &rec, bytes) else {
        c.refused += 1;
        return;
    };
    if !gl.pix.pos.valid {
        c.invalid_position += 1;
        return;
    }
    let canvas = Canvas::new(env.store, env.ds);
    // A strip of a wide image starts at its column (inferred from the table's word 7).
    let saved = gl.pix.pos.x;
    gl.pix.pos.x += h.column as f32 * gl.pix.zoom[0];
    emit(gl, c, &canvas, &img);
    gl.pix.pos.x = saved;
}

/// A bitmap: a set bit is a fragment of the raster position's colour at the position less the
/// origin; the position then moves. `rec` reads the image: the small form's rows are packed.
pub fn bitmap(gl: &mut Gl, c: &mut Counts, env: &Env<'_>, h: &Header, rec: &Record, orig: [f32; 2], mv: [f32; 2], bytes: &[u8]) {
    c.bitmaps += 1;
    if !gl.pix.pos.valid {
        c.invalid_position += 1;
        return;
    }
    let Some(Image { plane: Plane::Index(bits), w, .. }) = unpack(h, rec, bytes) else {
        c.refused += 1;
        return;
    };
    let canvas = Canvas::new(env.store, env.ds);
    let pos = gl.pix.pos;
    let (x0, y0) = ((pos.x - orig[0]).floor() as i64, (pos.y - orig[1]).floor() as i64);
    let h = bits.len() / w.max(1);
    if let Some(mut frags) = Frags::new(&canvas, FRAG_COLOUR, (x0, x0 + w as i64), (y0, y0 + h as i64)) {
        for (k, _) in bits.iter().enumerate().filter(|(_, &b)| b != 0) {
            frags.colour(x0 + (k % w) as i64, y0 + (k / w) as i64, pos.colour, pos.z);
        }
        c.fragments += frags.apply(&canvas);
    }
    gl.pix.pos.x += mv[0];
    gl.pix.pos.y += mv[1];
}

/// The passes an accumulation operation runs for `v`, each an operation and its value. Only a value
/// of exactly 1.0 splits: accumulate and add run twice at 0.5, load is a load at 0.5 then an
/// accumulate at 0.5, and multiply by 1.0 does nothing. Every other value, and a return, is one pass.
fn accumulation_passes(op: u32, v: f32) -> Vec<(u32, f32)> {
    match (op, v == 1.0) {
        (ACCUM | ACCUM_ADD, true) => vec![(op, 0.5), (op, 0.5)],
        (ACCUM_LOAD, true) => vec![(ACCUM_LOAD, 0.5), (ACCUM, 0.5)],
        (ACCUM_MULT, true) => Vec::new(),
        _ => vec![(op, v)],
    }
}

/// One accumulation operation over the window (the draw state's clip rectangle).
fn accumulate(gl: &Gl, c: &mut Counts, store: &Store, ds: &DrawState, op: u32, v: f32) {
    let Some(l) = &gl.layout else { return };
    if l.accumulation.is_empty() || !matches!(op, ACCUM | ACCUM_LOAD | ACCUM_RETURN | ACCUM_MULT | ACCUM_ADD) {
        return;
    }
    let passes = accumulation_passes(op, v);
    let colour = read_word(gl, ds);
    c.fragments += store.apply(StoreOp::Accumulate { ds, accumulation: l.accumulation.clone(), colour, passes: &passes }).fragments;
}

/// `accumulate` on the CPU store: `passes` over the window `ds` names, to the accumulation words.
/// Returns the pixels visited.
pub(in crate::dev::kona::back) fn accumulate_cpu(store: &Store, ds: &DrawState, accumulation: std::ops::Range<u32>, colour: Option<usize>, passes: &[(u32, f32)]) -> u64 {
    let canvas = Canvas::new(store, *ds);
    let mut fragments = 0;
    let words: Vec<WordArray<'_>> = accumulation.filter_map(|w| store.cpu().array(w as usize)).collect();
    // A 12-bit window's `colour` is a buffer number, read through `wide`.
    let is_wide = ds.colour_wide;
    let buffer = if is_wide { colour } else { None };
    let colour = if is_wide { None } else { colour.and_then(|w| store.cpu().array(w)) };
    let ds = &canvas.ds;
    let r = ds.clip;
    for y in r.y0..r.y1 {
        for x in r.x0..r.x1 {
            let Some(index) = canvas.at((x - ds.origin[0]) as i64, (y - ds.origin[1]) as i64) else { continue };
            // SAFETY: the pixel is inside the clip rectangle, inside the screen.
            let get = |k: usize| words.get(k).map_or(1.0, |a| f32::from_bits(unsafe { a.load(index) }));
            let put = |k: usize, v: f32| {
                if let Some(a) = words.get(k) {
                    // SAFETY: as above.
                    unsafe { a.store(index, v.to_bits()) };
                }
            };
            // SAFETY: as above.
            let src = if is_wide {
                // SAFETY: as above.
                buffer.map_or([0.0; 4], |b| components12(unsafe { wide::load_at(store.cpu(), ds.colour_base as usize, b, index) }))
            } else {
                colour.map_or([0.0; 4], |a| components8(unsafe { a.load(index) }))
            };
            for &(op, v) in passes {
                match op {
                    ACCUM | ACCUM_LOAD => (0..words.len().min(4)).for_each(|k| put(k, if op == ACCUM { get(k) } else { 0.0 } + v * src[k])),
                    ACCUM_MULT => (0..words.len()).for_each(|k| put(k, get(k) * v)),
                    ACCUM_ADD => (0..words.len()).for_each(|k| put(k, get(k) + v)),
                    _ => {
                        // Return: the accumulated colour times the value, to the draw buffers under the colour mask.
                        let out = [0, 1, 2, 3].map(|k| (get(k) * v).clamp(0.0, 1.0));
                        for &w in &ds.colour[..ds.colours as usize] {
                            if is_wide {
                                let (base, b) = (ds.colour_base as usize, w as usize);
                                // SAFETY: as above.
                                let old = unsafe { wide::load_at(store.cpu(), base, b, index) };
                                let new = out.map(|v| wide::from_fragment(colour13(v) as u32));
                                let kept = std::array::from_fn(|k| if ds.colour_mask[k] { new[k] } else { old[k] });
                                // SAFETY: as above.
                                unsafe { wide::store_at(store.cpu(), base, b, index, kept) };
                            } else if let Some(a) = store.cpu().array(w as usize) {
                                // SAFETY: as above.
                                let old = unsafe { a.load(index) };
                                let keep = (!ds.colour_mask[0] as u32 * 0xff) << 16 | (!ds.colour_mask[1] as u32 * 0xff) << 8 | (!ds.colour_mask[2] as u32 * 0xff) | (!ds.colour_mask[3] as u32 * 0xff) << 24;
                                let word = out.map(|v| (v * 255.0 + 0.5) as u32);
                                let new = word[3] << 24 | word[0] << 16 | word[1] << 8 | word[2];
                                // SAFETY: as above.
                                unsafe { a.store(index, (new & !keep) | (old & keep)) };
                            }
                        }
                    }
                }
            }
            fragments += 1;
        }
    }
    fragments
}

/// glClear's accumulation bit: the accumulation words of the window go to the clear value, one
/// component a word, under ownership and the clip rectangle.
pub fn clear_accumulation(gl: &Gl, c: &mut Counts, env: &Env<'_>) {
    let Some(l) = &gl.layout else { return };
    let values: Vec<u32> = l.accumulation.clone().map(|w| gl.pix.accum_clear[(w - l.accumulation.start) as usize].to_bits()).collect();
    c.fragments += env.store.apply(StoreOp::ClearAccumulation { ds: &env.ds, first: l.accumulation.start, values: &values }).fragments;
}

/// `clear_accumulation` on the CPU store: word `first + k` goes to `values[k]`.
pub(in crate::dev::kona::back) fn clear_accumulation_cpu(store: &Store, ds: &DrawState, first: u32, values: &[u32]) -> u64 {
    let canvas = Canvas::new(store, *ds);
    let r = ds.clip;
    let mut fragments = 0;
    for (k, &v) in values.iter().enumerate() {
        let Some(a) = store.cpu().array(first as usize + k) else { continue };
        for y in r.y0..r.y1 {
            for x in r.x0..r.x1 {
                if let Some(index) = canvas.at((x - ds.origin[0]) as i64, (y - ds.origin[1]) as i64) {
                    // SAFETY: the pixel is inside the clip rectangle, inside the screen.
                    unsafe { a.store(index, v) };
                    fragments += 1;
                }
            }
        }
    }
    fragments
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev::kona::stream::{Reader, Writer};

    fn header(w: u32, h: u32, format: u32, ty: u32, row_mode: u32) -> Header {
        Header { w, h, format, ty, offset: 0, dma: false, row_mode, column: 0 }
    }

    /// The size rule of the table: a 3 x 2 RGB image of bytes is rows of nine bytes padded to
    /// twelve under alignment 4, 21 bytes in all; under alignment 1 it is 18.
    #[test]
    fn the_image_length_follows_the_unpack_state() {
        let h = header(3, 2, FORMAT_RGB, TYPE_UNSIGNED_BYTE, 0);
        assert_eq!(h.image_words(&Record::default()), Some(6));
        assert_eq!(h.image_words(&Record { alignment: 1, ..Record::default() }), Some(5));
        // Skips move the start: two rows of 12, and the 4-byte word boundary rounds the end up.
        assert_eq!(h.image_words(&Record { skip_rows: 1, ..Record::default() }), Some(6));
        assert_eq!(h.image_words(&Record { skip_pixels: 1, alignment: 1, ..Record::default() }), Some(6));
        // Row mode 1 counts each row's words alone; a row of nine bytes starting at a word edge is three.
        assert_eq!(header(3, 2, FORMAT_RGB, TYPE_UNSIGNED_BYTE, 1).image_words(&Record::default()), Some(6));
        // An unknown format (14, which the pipe counts as no components) or type is no length, and an empty image carries nothing.
        assert_eq!(header(1, 1, 14, TYPE_BYTE, 0).image_words(&Record::default()), None);
        assert_eq!(header(1, 1, FORMAT_RGBA, 14, 0).image_words(&Record::default()), None);
        assert_eq!(header(0, 5, FORMAT_RGBA, TYPE_BYTE, 0).image_words(&Record::default()), Some(0));
        // A bitmap row of ten pixels is two bytes.
        assert_eq!(header(10, 3, FORMAT_COLOUR_INDEX, TYPE_BITMAP, 0).image_words(&Record { alignment: 1, ..Record::default() }), Some(2));
    }

    /// A guest's unpack state whose sizes overflow is no image size: the draw is refused, not a panic or a wrapped length.
    #[test]
    fn an_unpack_state_whose_sizes_overflow_has_no_image_size() {
        let big = Record { row_length: u32::MAX, skip_rows: u32::MAX, skip_pixels: u32::MAX, alignment: 8, ..Record::default() };
        assert_eq!(header(4, u32::MAX, FORMAT_RGBA, TYPE_FLOAT, 0).image_words(&big), None);
        assert_eq!(header(4, u32::MAX, FORMAT_RGBA, TYPE_FLOAT, 1).image_words(&big), None);
        assert_eq!(header(4, u32::MAX, FORMAT_RGBA, TYPE_FLOAT, 1).image_words(&Record::default()), None);
    }

    /// An unpack row length below the width is no size, not an underflow.
    #[test]
    fn a_row_length_below_the_width_has_no_image_size() {
        let rec = Record { row_length: 10, ..Record::default() };
        assert_eq!(header(100, 4, FORMAT_RGBA, TYPE_UNSIGNED_BYTE, 0).image_words(&rec), None);
        assert_eq!(header(100, 4, FORMAT_RGBA, TYPE_UNSIGNED_BYTE, 1).image_words(&rec), None);
        assert!(unpack(&header(100, 4, FORMAT_RGBA, TYPE_UNSIGNED_BYTE, 0), &rec, &[0; 2000]).is_none());
        assert_eq!(header(100, 4, FORMAT_RGBA, TYPE_UNSIGNED_BYTE, 0).image_words(&Record { row_length: 100, ..Record::default() }), Some(400));
    }

    /// A header that names more rows than the data holds, or none at all, is refused (or empty) before a
    /// row is laid out: a height of 2^32 - 1 once reserved and walked that many.
    #[test]
    fn a_header_naming_more_than_the_data_holds_is_refused_before_any_row_is_laid_out() {
        let rec = Record::default();
        for (w, h) in [(2, u32::MAX), (u32::MAX, 1), (u32::MAX, u32::MAX), (1 << 20, 1 << 20), (3, 3)] {
            for (format, ty) in [(FORMAT_RGBA, TYPE_UNSIGNED_BYTE), (FORMAT_COLOUR_INDEX, TYPE_BITMAP), (FORMAT_RED, TYPE_FLOAT), (FORMAT_DEPTH, TYPE_UNSIGNED_INT)] {
                assert!(unpack(&header(w, h, format, ty, 0), &rec, &[0; 8]).is_none(), "{w} by {h}, format {format}, type {ty}");
            }
        }
        // An empty rectangle is no rows at all, whatever the other side says.
        for (w, h) in [(0, u32::MAX), (u32::MAX, 0), (0, 0)] {
            let img = unpack(&header(w, h, FORMAT_RGBA, TYPE_UNSIGNED_BYTE, 0), &rec, &[]).unwrap();
            assert_eq!((img.w, img.h), (0, 0), "{w} by {h}");
        }
    }

    fn colours() -> Image {
        Image { w: 3, h: 2, plane: Plane::Colour(vec![[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 0.5], [0.0, 0.0, 1.0, 0.0], [1.0, 1.0, 1.0, 1.0], [0.25, 0.5, 0.75, 1.0], [0.0; 4]]) }
    }

    /// What a pack writes, an unpack of the same record reads back (to the type's precision),
    /// in every layout the table lists: each format and type, alignment, row length, skips and swap.
    #[test]
    fn pack_and_unpack_round_trip() {
        let img = colours();
        let records = [Record::default(), Record { alignment: 1, ..Record::default() }, Record { row_length: 5, skip_rows: 1, skip_pixels: 2, alignment: 8, ..Record::default() }, Record { swap_bytes: true, alignment: 2, ..Record::default() }];
        for rec in records {
            for (format, ty, eps) in [(FORMAT_RGBA, TYPE_UNSIGNED_BYTE, 1.0 / 255.0), (FORMAT_RGBA, TYPE_UNSIGNED_SHORT, 1e-4), (FORMAT_RGBA, TYPE_UNSIGNED_INT, 1e-6), (FORMAT_RGBA, TYPE_FLOAT, 0.0), (FORMAT_RGBA, TYPE_BYTE, 2.0 / 255.0), (FORMAT_RGBA, TYPE_SHORT, 1e-4), (FORMAT_RGBA, TYPE_INT, 1e-6), (FORMAT_RGBA, TYPE_8_8_8_8, 1.0 / 255.0), (FORMAT_RGBA, TYPE_4_4_4_4, 0.07), (FORMAT_RGBA, TYPE_5_5_5_1, 0.5), (FORMAT_RGBA, TYPE_10_10_10_2, 0.34), (FORMAT_RGB, TYPE_3_3_2, 0.2), (FORMAT_RGB, TYPE_UNSIGNED_BYTE, 1.0 / 255.0)] {
                let bytes = pack(&img, format, ty, 0, &rec).unwrap_or_else(|| panic!("{format} {ty}"));
                let h = header(3, 2, format, ty, 0);
                let words = h.image_words(&rec).unwrap() as usize;
                assert!(bytes.len() >= words * 4, "{format} {ty}: {} bytes, {words} words", bytes.len());
                // The stream starts at the word holding the first pixel.
                let from = h.geometry(&rec).unwrap().start / 4 * 4;
                let back = unpack(&h, &rec, &bytes[from..]).unwrap_or_else(|| panic!("{format} {ty}"));
                let (Plane::Colour(a), Plane::Colour(b)) = (&img.plane, &back.plane) else { panic!() };
                for (x, y) in a.iter().zip(b) {
                    let want = if format == FORMAT_RGB { [x[0], x[1], x[2], 1.0] } else { *x };
                    // The 3-3-2 and 5-5-5-1 forms hold too little of green or alpha to compare more tightly.
                    assert!(want.iter().zip(y).all(|(p, q)| (p - q).abs() <= eps + 1e-6), "{format} {ty} {rec:?}: {want:?} read back as {y:?}");
                }
            }
        }
    }

    /// Luminance reads as red plus green plus blue, clamped; index, stencil and depth round trip too.
    #[test]
    fn other_formats_pack_by_their_own_rules() {
        let img = Image { w: 2, h: 1, plane: Plane::Colour(vec![[0.25, 0.25, 0.25, 1.0], [0.9, 0.9, 0.9, 0.5]]) };
        let b = pack(&img, FORMAT_LUMINANCE, TYPE_UNSIGNED_BYTE, 0, &Record { alignment: 1, ..Record::default() }).unwrap();
        assert_eq!(&b[..2], &[191, 255]);
        let idx = Image { w: 3, h: 1, plane: Plane::Index(vec![0, 7, 200]) };
        let rec = Record { alignment: 1, ..Record::default() };
        let bytes = pack(&idx, FORMAT_COLOUR_INDEX, TYPE_UNSIGNED_BYTE, 0, &rec).unwrap();
        assert_eq!(unpack(&header(3, 1, FORMAT_COLOUR_INDEX, TYPE_UNSIGNED_BYTE, 0), &rec, &bytes).unwrap().plane, Plane::Index(vec![0, 7, 200]));
        let z = Image { w: 2, h: 1, plane: Plane::Depth(vec![0.0, 1.0]) };
        let bytes = pack(&z, FORMAT_DEPTH, TYPE_UNSIGNED_SHORT, 0, &rec).unwrap();
        assert_eq!(&bytes[..4], &[0, 0, 0xff, 0xff]);
        // A bitmap packs most significant bit first, or least when asked.
        let bits = Image { w: 10, h: 1, plane: Plane::Index(vec![1, 0, 0, 0, 0, 0, 0, 1, 1, 0]) };
        assert_eq!(&pack(&bits, FORMAT_COLOUR_INDEX, TYPE_BITMAP, 0, &rec).unwrap()[..2], &[0x81, 0x80]);
        assert_eq!(&pack(&bits, FORMAT_COLOUR_INDEX, TYPE_BITMAP, 0, &Record { lsb_first: true, ..rec }).unwrap()[..2], &[0x81, 0x01]);
    }

    /// The skips in a pack record are the guest's, so the packer sizes its buffer with checked arithmetic and
    /// refuses one past its cap: a skip of 2^32 rows must not ask the allocator for terabytes.
    #[test]
    fn a_huge_pack_skip_is_no_buffer() {
        let img = Image { w: 8000, h: 1, plane: Plane::Colour(vec![[0.0; 4]; 8000]) };
        let rec = Record { alignment: 1, ..Record::default() };
        assert_eq!(packed_len(8000, 1, FORMAT_RED, TYPE_UNSIGNED_SHORT, 0, &rec), Some(16000));
        for skipped in [Record { skip_rows: u32::MAX, ..rec }, Record { skip_pixels: u32::MAX, ..rec }, Record { skip_rows: 1 << 20, row_length: 1 << 20, ..rec }] {
            assert!(pack(&img, FORMAT_RED, TYPE_UNSIGNED_SHORT, 0, &skipped).is_none(), "{skipped:?}");
        }
        // A skip within range is built, with the image after it.
        let b = pack(&img, FORMAT_RED, TYPE_UNSIGNED_SHORT, 0, &Record { skip_rows: 2, ..rec }).unwrap();
        assert_eq!(b.len(), 3 * 16000);
        assert_eq!(packed_len(1, 1, FORMAT_RED, TYPE_UNSIGNED_BYTE, 0, &Record { skip_rows: u32::MAX, row_length: u32::MAX, ..rec }), Some(u32::MAX as u64 * u32::MAX as u64 + u32::MAX as u64));
    }

    /// The extension formats: ABGR keeps its components in the order alpha, blue, green, red; CMYK and CMYKA
    /// are sized by the pipe's component table (four and five) so a header's image words are consumed, and refused.
    #[test]
    fn the_extension_formats_have_their_sizes_and_abgr_its_order() {
        let rec = Record { alignment: 1, ..Record::default() };
        let rgba = Image { w: 1, h: 1, plane: Plane::Colour(vec![[1.0, 0.5, 0.25, 0.0]]) };
        let b = pack(&rgba, FORMAT_ABGR, TYPE_UNSIGNED_BYTE, 0, &rec).unwrap();
        assert_eq!(&b[..4], &[0, 64, 128, 255], "alpha, blue, green, red");
        assert_eq!(unpack(&header(1, 1, FORMAT_ABGR, TYPE_UNSIGNED_BYTE, 0), &rec, &b).unwrap().plane, Plane::Colour(vec![[1.0, 128.0 / 255.0, 64.0 / 255.0, 0.0]]));
        assert_eq!(pixel_bytes(FORMAT_ABGR, TYPE_UNSIGNED_SHORT), Some(8));
        // The packed types are a whole pixel in the format's order from the high bits: alpha first.
        assert_eq!((pixel_bytes(FORMAT_ABGR, TYPE_4_4_4_4), pixel_bytes(FORMAT_ABGR, TYPE_8_8_8_8), pixel_bytes(FORMAT_ABGR, TYPE_3_3_2)), (Some(2), Some(4), None));
        let rec2 = Record { alignment: 1, ..Record::default() };
        let b = pack(&rgba, FORMAT_ABGR, TYPE_4_4_4_4, 0, &rec2).unwrap();
        assert_eq!(&b[..2], &[0x04, 0x8f], "alpha 0, blue 4/15, green 8/15, red 15/15 from the high nibble");
        let b = pack(&rgba, FORMAT_ABGR, TYPE_8_8_8_8, 0, &rec2).unwrap();
        assert_eq!(&b[..4], &[0, 64, 128, 255]);
        assert_eq!(header(3, 2, FORMAT_ABGR, TYPE_4_4_4_4, 0).image_words(&rec2), Some(3), "a draw's words are consumed: two rows of three shorts");
        assert_eq!(unpack(&header(1, 1, FORMAT_ABGR, TYPE_8_8_8_8, 0), &rec2, &b).unwrap().plane, Plane::Colour(vec![[1.0, 128.0 / 255.0, 64.0 / 255.0, 0.0]]));
        assert_eq!((pixel_bytes(FORMAT_CMYK, TYPE_UNSIGNED_BYTE), pixel_bytes(FORMAT_CMYKA, TYPE_UNSIGNED_BYTE)), (Some(4), Some(5)));
        assert!(unpack(&header(1, 1, FORMAT_CMYK, TYPE_UNSIGNED_BYTE, 0), &rec, &[0; 4]).is_none());
        assert!(pack(&rgba, FORMAT_CMYKA, TYPE_UNSIGNED_BYTE, 0, &rec).is_none());
        assert_eq!(header(3, 2, FORMAT_CMYKA, TYPE_UNSIGNED_BYTE, 0).image_words(&rec), Some(8), "3 x 2 pixels of 5 bytes, rows packed by 1");
    }

    /// The destination's low address bits lead the buffer, and a row of 3 bytes pads to the alignment.
    #[test]
    fn a_read_starts_at_the_destinations_byte_offset() {
        let img = Image { w: 3, h: 2, plane: Plane::Colour(vec![[1.0; 4]; 6]) };
        let b = pack(&img, FORMAT_RED, TYPE_UNSIGNED_BYTE, 2, &Record::default()).unwrap();
        assert_eq!(b, vec![0, 0, 255, 255, 255, 0, 255, 255, 255, 0, 0, 0]);
    }

    /// The transfer stages: scale and bias with a clamp, the index shift and offset, and the
    /// maps only when their flag is on.
    #[test]
    fn transfer_scale_bias_and_maps() {
        let mut p = Pixels::default();
        p.scale = [0.5, 1.0, 1.0, 1.0];
        p.bias = [0.0, 0.5, 0.0, 0.0];
        assert_eq!(p.colour([1.0, 0.75, 0.0, 1.0]), [0.5, 1.0, 0.0, 1.0]);
        p.map_colour = true;
        p.maps.insert(MAP_RED_TO_RED, Map { max: 0.0, values: vec![1.0, 0.0] });
        assert_eq!(p.colour([1.0, 0.0, 0.0, 1.0])[0], 0.0, "a two-entry map flips red");
        p.suspended = true;
        assert_eq!(p.colour([1.0, 0.75, 0.0, 1.0]), [1.0, 0.75, 0.0, 1.0], "suspended, nothing applies");
        p.suspended = false;
        p.index_shift = -1;
        p.index_offset = 3;
        assert_eq!(p.integer(10, MAP_INDEX_TO_INDEX, false), 8);
        p.maps.insert(MAP_STENCIL_TO_STENCIL, Map { max: 0.0, values: vec![9.0, 8.0, 7.0] });
        assert_eq!(p.integer(0, MAP_STENCIL_TO_STENCIL, true), 7, "a lookup past the table takes the last entry");
    }

    /// Only a value of exactly 1.0 makes an accumulation operation two passes.
    #[test]
    fn only_a_value_of_one_splits_an_accumulation_into_passes() {
        assert_eq!(accumulation_passes(ACCUM, 1.0), vec![(ACCUM, 0.5), (ACCUM, 0.5)]);
        assert_eq!(accumulation_passes(ACCUM_ADD, 1.0), vec![(ACCUM_ADD, 0.5), (ACCUM_ADD, 0.5)]);
        assert_eq!(accumulation_passes(ACCUM_LOAD, 1.0), vec![(ACCUM_LOAD, 0.5), (ACCUM, 0.5)]);
        assert_eq!(accumulation_passes(ACCUM_MULT, 1.0), vec![]);
        assert_eq!(accumulation_passes(ACCUM_RETURN, 1.0), vec![(ACCUM_RETURN, 1.0)]);
        for op in [ACCUM, ACCUM_LOAD, ACCUM_MULT, ACCUM_ADD, ACCUM_RETURN] {
            for v in [0.0, 0.5, 0.999_999_9, 1.000_000_1, 2.0, -1.0] {
                assert_eq!(accumulation_passes(op, v), vec![(op, v)], "{op:#x} by {v}");
            }
        }
    }

    /// The raster position keeps the colour index and texture coordinates current when it was set.
    #[test]
    fn the_raster_position_keeps_the_index_and_texture_it_was_set_under() {
        let mut gl = Gl::default();
        (gl.index, gl.texcoord) = (7.0, [0.1, 0.2, 0.3, 0.4]);
        raster_position(&mut gl, [0.0, 0.0, 0.0, 1.0]);
        (gl.index, gl.texcoord) = (9.0, [1.0; 4]);
        assert_eq!((gl.pix.pos.index, gl.pix.pos.texture), (7.0, [0.1, 0.2, 0.3, 0.4]));
    }

    /// What the context keeps of the pixel operations is saved and restored.
    #[test]
    fn the_pixel_state_round_trips_through_a_stream() {
        let mut p = Pixels::default();
        p.unpack.alignment = 1;
        p.pack.swap_bytes = true;
        p.scale[2] = 0.25;
        p.zoom = [2.0, -1.0];
        p.maps.insert(MAP_INDEX_TO_RED, Map { max: 65535.0, values: vec![1.0, 2.0, 3.0] });
        p.read = Some(2);
        p.pos = RasterPos { valid: false, x: 3.5, y: 4.5, z: 9, colour: [0.1, 0.2, 0.3, 0.4], ..RasterPos::default() };
        p.pending = Some([1, 2, 3, 4, 5, 6, 7, 8]);
        let mut w = Writer::default();
        p.visit(&mut w);
        let mut q = Pixels::default();
        let mut r = Reader::new(&w.out);
        q.visit(&mut r);
        assert!(r.finish().is_ok());
        assert_eq!(q, p);
    }

    /// A plain byte draw stores what the general path stores; an empty colour map switched on forces
    /// the general path without changing the result.
    #[test]
    fn plain_byte_draws_store_what_the_general_path_stores() {
        plain_byte_draws_match_the_general_path(false);
    }

    /// The same in a 12-bit window; the blend, which the plain path has no 12-bit form of, takes the general path.
    #[test]
    fn plain_byte_draws_in_a_12_bit_window_store_what_the_general_path_stores() {
        plain_byte_draws_match_the_general_path(true);
    }

    fn plain_byte_draws_match_the_general_path(wide: bool) {
        use crate::dev::kona::back::raster::multisample::Samples;
        use crate::dev::kona::back::raster::ops::{BlendFactor, Compare, LogicOp, Ownership};
        use crate::dev::kona::back::raster::Rect;
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut seed = 0x9e37_79b9u32;
        let mut rnd = move |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % n
        };
        let (mut plain, mut other) = (0, 0);
        for case in 0..600 {
            let (w, ht) = (1 + rnd(40), 1 + rnd(24));
            let format = if rnd(2) == 0 { FORMAT_RGBA } else { FORMAT_RGB };
            let (x0, y0) = (rnd(40) as i32, rnd(30) as i32);
            let mut ds = DrawState { origin: [rnd(12) as i32, rnd(12) as i32], colour: if wide { [0, 1] } else { [2, 3] }, colours: rnd(3) as u8, colour_wide: wide, colour_base: if wide { 2 } else { 0 }, ..DrawState::default() };
            ds.clip = Rect { x0, y0, x1: (x0 + 1 + rnd(40) as i32).min(64), y1: (y0 + 1 + rnd(30) as i32).min(48) };
            let ops = rnd(24);
            match ops {
                1 => ds.alpha = crate::dev::kona::back::raster::AlphaTest { enabled: true, func: Compare::Less, reference: 4000 },
                2 => (ds.stencil_bits, ds.stencil_word, ds.stencil.enabled, ds.stencil.func, ds.stencil.reference) = (8, 5, true, Compare::Notequal, 7),
                3 => (ds.depth_bits, ds.depth_word, ds.depth_test) = (24, 4, true),
                4 => (ds.blend.enabled, ds.blend.src, ds.blend.dst) = (true, BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha),
                5 => ds.logic = Some(LogicOp::Xor),
                6 => ds.colour_mask = [true, false, true, true],
                7 => ds.ownership = Some(Ownership { reference: 1, mask: 3 }),
                // A stencil plane that is not enabled, and a depth plane that is not tested, change nothing.
                8 => (ds.stencil_bits, ds.stencil_word, ds.depth_bits, ds.depth_word) = (8, 5, 24, 4),
                9 => ds.samples = Some(Samples { count: 4, at: [[2, 2]; 8], cover: !0, alpha_to_mask: false, alpha_to_one: false, colour: (6, 3), depth: (0, 0), stencil: (0, 0) }),
                _ => {}
            }
            // Case 4 blends by source alpha, which the plain path takes in an 8-bit window.
            let fragment_ops = matches!(ops, 1..=3 | 5..=7 | 9) || (wide && ops == 4);
            let mut gl = Gl::default();
            gl.pix.zoom = [[1.0, 1.0], [1.0, 1.0], [2.0, 1.0], [1.0, 0.5]][rnd(4) as usize];
            gl.pix.pos.valid = rnd(8) != 0;
            let susp = rnd(6) == 0;
            gl.pix.pos.x = rnd(70) as f32 - 3.0 + [0.0, 0.5][rnd(2) as usize];
            gl.pix.pos.y = rnd(50) as f32 - 3.0;
            gl.pix.unpack = Record { swap_bytes: rnd(2) == 0, lsb_first: rnd(2) == 0, alignment: [1, 2, 4, 8][rnd(4) as usize], row_length: [0, 0, w + rnd(5)][rnd(3) as usize], skip_rows: rnd(2), skip_pixels: rnd(3), ..Record::default() };
            let hdr = Header { w, h: ht, format, ty: TYPE_UNSIGNED_BYTE, offset: rnd(2) * 2, dma: false, row_mode: rnd(2), column: [0, 0, 5][rnd(3) as usize] };
            let words = hdr.image_words(&gl.pix.unpack).unwrap() as usize;
            let mut bytes: Vec<u8> = (0..words * 4).map(|_| rnd(256) as u8).collect();
            // Now and then a draw too short for its header: refused by both paths alike.
            let short = rnd(15) == 0;
            if short {
                bytes.truncate(bytes.len() / 2);
            }
            let ragged = rnd(6) == 0;
            if ragged {
                (0..1 + rnd(3)).for_each(|_| {
                    bytes.pop();
                });
            }
            let identity = rnd(4) != 0;
            let did: Vec<u32> = (0..64 * 48).map(|_| rnd(8) << 2).collect();
            let run = |general: bool| {
                let store = Store::new(64, 48);
                (2..=8).chain([DID_PLANE]).for_each(|w| store.cpu().ensure(w));
                did.iter().enumerate().for_each(|(i, &v)| unsafe { store.cpu().array(DID_PLANE).unwrap().store(i, v) });
                let mut gl = gl.clone();
                if !identity {
                    gl.pix.bias = [0.0, 0.125, 0.0, 0.0];
                }
                if susp {
                    if general {
                        gl.pix.bias = [0.0; 4];
                    } else {
                        gl.pix.suspended = true;
                    }
                }
                gl.pix.map_colour = general;
                let env = Env { store: &store, ds };
                let mut c = Counts::default();
                let h = [hdr.w, hdr.h, hdr.format, hdr.ty, hdr.offset, 0, hdr.row_mode, hdr.column];
                let taken = plain_plan(&gl, &env, &hdr, &gl.pix.unpack_in_force(), &bytes).is_ok();
                draw(&mut gl, &mut c, &env, &h, &bytes);
                (c.misses, c.notes) = (0, Vec::new());
                let mut hash = DefaultHasher::new();
                (2..=8).for_each(|w| (0..64 * 48).for_each(|i| unsafe { store.cpu().array(w).unwrap().load(i) }.hash(&mut hash)));
                (hash.finish(), format!("{c:?}"), taken)
            };
            let (a, b) = (run(false), run(true));
            assert_eq!((a.0, &a.1), (b.0, &b.1), "case {case}: {w}x{ht} format {format} ops {ops}");
            assert!(!b.2, "case {case}: the general path is forced");
            let plain_state = !fragment_ops && (identity || susp) && gl.pix.zoom == [1.0; 2] && gl.pix.pos.valid;
            assert!(!a.2 || plain_state, "case {case}: taken under a fragment operation, a transfer scale, a zoom or no position");
            assert!(a.2 || short || ragged || !plain_state, "case {case}: the plain path was not taken");
            if a.2 {
                plain += 1;
            } else {
                other += 1;
            }
        }
        assert!(plain > 100 && other > 100, "plain {plain} other {other}");
    }

    /// Blending byte pixels by source alpha stores what the general path stores, over random stored pixels: edge
    /// alphas, clip, origin, positions part off the screen, one or two colour buffers, RGBA and RGB.
    #[test]
    fn plain_blend_by_source_alpha_stores_what_the_general_path_stores() {
        use crate::dev::kona::back::raster::Rect;
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut seed = 0x2545_f491u32;
        let mut rnd = move |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % n
        };
        let mut landed = 0;
        for case in 0..800 {
            let (w, ht) = (1 + rnd(40), 1 + rnd(24));
            let format = if rnd(4) == 0 { FORMAT_RGB } else { FORMAT_RGBA };
            let (x0, y0) = (rnd(20) as i32, rnd(15) as i32);
            let mut ds = DrawState { origin: [rnd(5) as i32, rnd(5) as i32], colour: [2, 3], colours: 1 + rnd(2) as u8, ..DrawState::default() };
            ds.clip = Rect { x0, y0, x1: (x0 + 8 + rnd(50) as i32).min(64), y1: (y0 + 6 + rnd(36) as i32).min(48) };
            (ds.blend.enabled, ds.blend.src, ds.blend.dst) = (true, BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha);
            let mut gl = Gl::default();
            gl.pix.pos.valid = true;
            gl.pix.pos.x = rnd(60) as f32 - 8.0;
            gl.pix.pos.y = rnd(44) as f32 - 6.0;
            gl.pix.unpack = Record { alignment: [1, 4][rnd(2) as usize], ..Record::default() };
            let hdr = Header { w, h: ht, format, ty: TYPE_UNSIGNED_BYTE, offset: 0, dma: false, row_mode: 0, column: 0 };
            let words = hdr.image_words(&gl.pix.unpack).unwrap() as usize;
            let byte = |rnd: &mut dyn FnMut(u32) -> u32| [0, 1, 254, 255][rnd(4) as usize].max(if rnd(2) == 0 { 0 } else { rnd(256) });
            let bytes: Vec<u8> = (0..words * 4).map(|_| byte(&mut rnd) as u8).collect();
            let stored: Vec<u32> = (0..2 * 64 * 48).map(|_| rnd(u32::MAX)).collect();
            let run = |general: bool| {
                let store = Store::new(64, 48);
                (2..=3).for_each(|w| store.cpu().ensure(w));
                stored.iter().enumerate().for_each(|(i, &v)| unsafe { store.cpu().array(2 + i / (64 * 48)).unwrap().store(i % (64 * 48), v) });
                let mut gl = gl.clone();
                gl.pix.map_colour = general;
                let env = Env { store: &store, ds };
                let mut c = Counts::default();
                let taken = plain_plan(&gl, &env, &hdr, &gl.pix.unpack_in_force(), &bytes).is_ok();
                draw(&mut gl, &mut c, &env, &[hdr.w, hdr.h, hdr.format, hdr.ty, 0, 0, 0, 0], &bytes);
                (c.misses, c.notes) = (0, Vec::new());
                let mut hash = DefaultHasher::new();
                (2..=3).for_each(|w| (0..64 * 48).for_each(|i| unsafe { store.cpu().array(w).unwrap().load(i) }.hash(&mut hash)));
                (hash.finish(), format!("{c:?}"), taken, c.fragments)
            };
            let (a, b) = (run(false), run(true));
            assert_eq!((a.0, &a.1), (b.0, &b.1), "case {case}: {w}x{ht} format {format}");
            assert!(a.2 && !b.2, "case {case}: the plain path takes the blend, and the general one is forced");
            landed += (a.3 > 0) as u32;
        }
        assert!(landed > 300, "only {landed} cases put a pixel on the screen");
    }

    /// Of every blend, only source alpha over takes the plain path; any other factor or equation takes the general one.
    #[test]
    fn only_the_source_alpha_blend_takes_the_plain_path() {
        use crate::dev::kona::back::raster::Rect;
        let store = Store::new(64, 48);
        (2..=3).for_each(|w| store.cpu().ensure(w));
        let mut gl = Gl::default();
        gl.pix.pos.valid = true;
        let hdr = Header { w: 4, h: 4, format: FORMAT_RGBA, ty: TYPE_UNSIGNED_BYTE, offset: 0, dma: false, row_mode: 0, column: 0 };
        let bytes = vec![0x80u8; 4 * 4 * 4];
        use BlendFactor::*;
        let factors = [Zero, One, SrcColour, OneMinusSrcColour, SrcAlpha, OneMinusSrcAlpha, DstAlpha, OneMinusDstAlpha, DstColour, OneMinusDstColour, SrcAlphaSaturate, ConstantColour, OneMinusConstantColour, ConstantAlpha, OneMinusConstantAlpha];
        let eqs = [BlendEq::Add, BlendEq::Subtract, BlendEq::ReverseSubtract, BlendEq::Min, BlendEq::Max];
        let cases: Vec<_> = factors.iter().flat_map(|&s| factors.iter().map(move |&d| (s, d))).flat_map(|(s, d)| eqs.iter().flat_map(move |&e| [(s, d, e, true), (s, d, e, false)])).collect();
        for (s, d, e, on) in cases {
            let mut ds = DrawState { colour: [2, 3], colours: 2, clip: Rect { x0: 0, y0: 0, x1: 64, y1: 48 }, ..DrawState::default() };
            ds.blend.constant = [1, 2, 3, 4];
            (ds.blend.enabled, ds.blend.src, ds.blend.dst, ds.blend.eq) = (on, s, d, e);
            let env = Env { store: &store, ds };
            let want = !on || (s, d, e) == (SrcAlpha, OneMinusSrcAlpha, BlendEq::Add);
            assert_eq!(plain_plan(&gl, &env, &hdr, &gl.pix.unpack_in_force(), &bytes).is_ok(), want, "blend {on} {s:?} {d:?} {e:?}");
        }
    }

    /// A draw off the plain path is reported once per reason, with the state that sent it there.
    #[test]
    fn a_draw_off_the_plain_path_is_reported_once_per_reason() {
        let store = Store::new(64, 48);
        (2..=8).for_each(|w| store.cpu().ensure(w));
        let ds = DrawState { colour: [2, 3], colours: 1, clip: crate::dev::kona::back::raster::Rect { x0: 0, y0: 0, x1: 64, y1: 48 }, ..DrawState::default() };
        let env = Env { store: &store, ds };
        let (mut gl, mut c) = (Gl::default(), Counts::default());
        gl.pix.pos.valid = true;
        gl.pix.zoom = [2.0, 2.0];
        let bytes = vec![0x80u8; 8 * 8 * 4];
        let h = [8, 8, FORMAT_RGBA, TYPE_UNSIGNED_BYTE, 0, 0, 0, 0];
        draw(&mut gl, &mut c, &env, &h, &bytes);
        draw(&mut gl, &mut c, &env, &h, &bytes);
        let n = c.notes.len();
        assert!(n > 1 && c.notes.iter().all(|t| t.contains("(Zoom)") && t.len() < 96), "{:?}", c.notes);
        assert!(c.notes[0].contains("zoom 2 2") && c.notes[1].contains("blend 0 One Zero Add"), "{:?}", c.notes);
        gl.pix.zoom = [1.0, 1.0];
        draw(&mut gl, &mut c, &env, &h, &bytes);
        assert_eq!(c.notes.len(), n, "the plain path reports nothing");
        draw(&mut gl, &mut c, &env, &[8, 8, FORMAT_RGBA, TYPE_UNSIGNED_SHORT, 0, 0, 0, 0], &[0; 8 * 8 * 8]);
        assert!(c.notes.len() == 2 * n && c.notes[n].contains("(Format)"), "{:?}", c.notes);
    }
}
