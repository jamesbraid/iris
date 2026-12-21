//! Display composition in two steps, the way Newport's compositor works:
//!
//! 1. `Frame::snapshot`, taken by the display thread just after the vertical
//!    blank (so the guest's retrace-time updates are in): copies the planes
//!    and decodes every piece of board state into flat buffers and small
//!    tables, in display order. All board-specific decisions are made here:
//!    the VC3 window-ID runs become a window ID per pixel (main and overlay),
//!    the XMAP mode words become a descriptor per window ID, the DAC gamma
//!    becomes an 8-bit table, the cursor glyph a 2-bit-per-pixel image.
//! 2. `Frame::compose`: one pass over the pixels, cursor first, then the
//!    overlay, then the main planes through their window ID's descriptor,
//!    then gamma. Each pixel depends only on the buffers at its own position
//!    and on the small tables, so the same pass can run as a fragment shader
//!    with the buffers uploaded as textures.
//!
//! The displayed size comes from the VC3 (see `display_size`): IRIX runs
//! the same board from 1024x768 to 1600x1200, with the screen's top row at
//! framebuffer row height - 1 (the window origin X uses). W x H is the
//! whole framebuffer, of which the screen is the bottom-left corner.
//!
//! Output: stride `OUT_STRIDE`, `0xFFBBGGRR` (red in the low byte), what the
//! display thread cuts the screen's frame from.

use super::dcb::Dcb;
use super::pixmem::{Buffer, Kind, TILE_H};
use crate::display::Mark;
use super::rss::{self, Rss};

pub const W: usize = rss::WIDTH;
pub const H: usize = rss::HEIGHT;
pub const OUT_STRIDE: usize = iris_display::disp::FB_STRIDE;
/// What the board displays before IRIX loads its VC3 tables.
pub const DEFAULT_SIZE: (usize, usize) = (1280, 1024);
/// Largest cursor glyph (64x64).
pub const CURSOR_MAX: usize = 64;

/// How a window ID's main planes display. `rgb`: the pixel is `0x00BBGGRR`;
/// otherwise its low `index_mask` bits index the colormap from `cmap_base`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MainMode {
    pub rgb: bool,
    pub cmap_base: u16,
    /// Colour index planes shown: 8 for format 1 (the X server's CI8
    /// windows draw through mask 0xFF and leave the planes above alone,
    /// so they hold whatever an earlier window wrote), 12 otherwise.
    pub index_mask: u16,
    /// Pixel pairs (see `rss::Pair`) in this layout: buffer A, or B when
    /// the window ID's BUF_SELECT bit is set.
    pub pair: Option<rss::Pair>,
}

impl MainMode {
    /// Decode an XMAP main mode word: format in bits 4:0 (4 and up RGB),
    /// colormap block in 9:5.
    pub fn of(m: u32) -> Self {
        MainMode {
            rgb: m & 0x1F >= 4,
            cmap_base: (((m >> 5) & 0x1F) * 256) as u16,
            index_mask: if m & 0x1F == 1 { 0xFF } else { 0xFFF },
            pair: pair_format(m),
        }
    }
}

/// XMAP main mode formats (bits 4:0) that display pixel pairs, traced
/// with GL's 12-bit double-buffered visuals, the kernel's swaps flipping
/// BUF_SELECT: 5 the 4:4:4 layout (RGBA 4,4,4,4: electropaint, PP1 pixel
/// type 0) and 7 the 5:5:5 one (RGBA 5,5,5,1: octahedra, pixel type 1).
/// 0x15 is GL's 24-bit double-buffered visual (two pages).
pub(super) fn pair_format(mode: u32) -> Option<rss::Pair> {
    match mode & 0x1F {
        5 => Some(rss::Pair::P444),
        7 => Some(rss::Pair::P555),
        _ => None,
    }
}

/// How a window ID's overlay planes display: off, or a non-zero 8-bit value
/// indexing the colormap from `cmap_base` (0 shows the main planes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverlayMode {
    pub on: bool,
    pub cmap_base: u16,
}

/// One displayed frame's worth of decoded board state. Plain data, valid
/// zeroed; build with `plain::boxed_zeroed` and fill with `snapshot`.
#[repr(C)]
pub struct Frame {
    /// Displayed size (at most W x H).
    pub width: usize,
    pub height: usize,
    /// Main planes, display order (row 0 at the top).
    pub main: [u32; W * H],
    /// Overlay planes (8 bits used), display order.
    pub overlay: [u8; W * H],
    /// Window ID of each pixel, main and overlay planes, display order.
    pub did_main: [u8; W * H],
    pub did_overlay: [u8; W * H],
    pub main_mode: [MainMode; 32],
    pub overlay_mode: [OverlayMode; 32],
    /// Colormap 0, `0x00RRGGBB`.
    pub cmap: [u32; 8192],
    /// DAC gamma reduced to 8 bits, per input level: [red, green, blue].
    pub gamma: [[u8; 3]; 256],
    /// The same table at the DAC's own ten bits (`gamma` is each value >> 2).
    pub gamma10: [[u16; 3]; 256],
    /// DAC pixel mask is zero: the screen is blanked.
    pub blank: bool,
    pub cursor_on: bool,
    /// Top-left corner on screen, and the glyph's size (32 or 64).
    pub cursor_x: i32,
    pub cursor_y: i32,
    pub cursor_size: usize,
    /// Glyph, 2 bits a pixel (0 transparent), CURSOR_MAX x CURSOR_MAX.
    pub cursor: [u8; CURSOR_MAX * CURSOR_MAX],
    /// Colours of cursor values 1..3 (index 0 unused), `0x00RRGGBB`.
    pub cursor_rgb: [u32; 4],
}

impl Frame {
    /// Take the frame: copy the planes and decode the display state.
    pub fn snapshot(&mut self, rss: &Rss, dcb: &Dcb) {
        self.snapshot_rows(rss, dcb, 0..usize::MAX);
    }

    /// `snapshot` for the display rows `rows` alone (clamped to the screen); every table is decoded, the
    /// planes and window IDs of the other rows are left as they were.
    pub fn snapshot_rows(&mut self, rss: &Rss, dcb: &Dcb, rows: std::ops::Range<usize>) {
        (self.width, self.height) = display_size(dcb);
        let (w, h) = (self.width, self.height);
        let rows = rows.start.min(h)..rows.end.min(h);
        let (main, overlay) = scanout_buffers(rss, dcb);
        // Double buffering: window IDs with their BUF_SELECT bit show
        // buffer B. The window-ID runs are decoded below; this pass needs
        // them first, so decode them before the planes.
        let select = dcb.xmap.buf_select();
        let back = Buffer::new(dcb.xmap.dib_pointers() >> 10, Kind::Wide, rss.reg(rss::reg::MGRAS_PP1_DRB_SIZE));
        for did in 0..32u32 {
            let m = dcb.xmap.main_mode(did);
            self.main_mode[did as usize] = MainMode::of(m);
            let o = dcb.xmap.overlay_mode(did);
            self.overlay_mode[did as usize] = OverlayMode { on: o != 0, cmap_base: (((o >> 3) & 0x1F) * 256) as u16 };
        }
        // Window IDs whose pixels are the main buffer's words as they are:
        // a row of only those needs no pass over its pixels.
        let plain: [bool; 32] = std::array::from_fn(|did| self.main_mode[did].pair.is_none() && select >> did & 1 == 0);
        let mut runs = Vec::with_capacity(64);
        let mut row = [0u32; W];
        let mut row_b = [0u32; W];
        for y in rows.clone() {
            let dst = y * W;
            let fb_y = (h - 1 - y) as u32;
            dcb.vc3.main_did_runs(y, &mut runs);
            fill_did_row(&mut self.did_main[dst..dst + W], &mut runs);
            rss.mem.read_row(&main, fb_y, &mut self.main[dst..dst + w]);
            if runs.iter().any(|r| !plain[r.1 as usize & 31]) {
                if select != 0 {
                    rss.mem.read_row(&back, fb_y, &mut row_b[..w]);
                }
                for x in 0..w {
                    let did = self.did_main[dst + x] & 31;
                    let b = select >> did & 1 != 0;
                    let mode = self.main_mode[did as usize];
                    if let Some(pair) = mode.pair {
                        self.main[dst + x] = pair.unpack(self.main[dst + x], b) & 0xFF_FFFF;
                    } else if b && !mode.rgb {
                        // Colour index: B is the word's high 12 bits
                        // (`rss::ci_pixtype`).
                        self.main[dst + x] = (self.main[dst + x] >> 12) & 0xFFF;
                    } else if b {
                        self.main[dst + x] = row_b[x];
                    }
                }
            }
            match overlay {
                Some(o) => {
                    rss.mem.read_row(&o, fb_y, &mut row[..w]);
                    for (d, s) in self.overlay[dst..dst + w].iter_mut().zip(&row[..w]) {
                        *d = *s as u8;
                    }
                }
                None => self.overlay[dst..dst + w].fill(0),
            }
        }
        for y in rows {
            dcb.vc3.overlay_did_runs(y, &mut runs);
            fill_did_row(&mut self.did_overlay[y * W..(y + 1) * W], &mut runs);
        }
        self.cmap.copy_from_slice(&dcb.cmap[0].pal);
        for (g, d) in self.gamma.iter_mut().zip(dcb.dac.gamma.iter()) {
            *g = [(d[0] >> 2) as u8, (d[1] >> 2) as u8, (d[2] >> 2) as u8];
        }
        self.gamma10 = dcb.dac.gamma;
        self.blank = dcb.dac.pixmask() == 0;
        self.cursor_on = false;
        if let Some((cx, cy, size, glyph)) = dcb.vc3.cursor() {
            self.cursor_on = true;
            (self.cursor_x, self.cursor_y, self.cursor_size) = (cx, cy, size);
            let sram = &dcb.vc3.sram;
            let words_per_row = size / 16;
            let plane_words = size * words_per_row;
            let bit = |plane: usize, row: usize, col: usize| -> u8 {
                let w = sram[(glyph + plane * plane_words + row * words_per_row + col / 16) & 0x7FFF];
                (w >> (15 - col % 16)) as u8 & 1
            };
            for row in 0..size {
                for col in 0..size {
                    self.cursor[row * CURSOR_MAX + col] = bit(0, row, col) | bit(1, row, col) << 1;
                }
            }
            // Cursor colours sit in the colormap at the XMAP's cursor base;
            // past its end they read as white.
            let base = dcb.xmap.cursor_cmap_base();
            for c in 1..4 {
                self.cursor_rgb[c] = self.cmap.get(base + c).copied().unwrap_or(0xFF_FFFF);
            }
        }
    }

    /// One pixel, `0xFFBBGGRR`. `x`, `y` in display coordinates.
    #[inline]
    pub fn pixel(&self, x: usize, y: usize) -> u32 {
        match self.levels(x, y) {
            None => 0xFF00_0000,
            Some([r, g, b]) => self.gamma_rgb(r, g, b),
        }
    }

    /// One pixel with the gamma's ten bits a channel, `x2b10g10r10` (red in the low ten bits, bits 31:30
    /// zero); its top 8 bits of each channel are `pixel`'s.
    #[inline]
    pub fn pixel10(&self, x: usize, y: usize) -> u32 {
        match self.levels(x, y) {
            None => 0,
            Some([r, g, b]) => {
                let lvl = |v: u32, comp: usize| self.gamma10[(v & 0xFF) as usize][comp] as u32;
                lvl(b, 2) << 20 | lvl(g, 1) << 10 | lvl(r, 0)
            }
        }
    }

    /// The three input levels (red, green, blue; the colormap's entry or the RGB planes' channels) the DAC's gamma
    /// looks up for a pixel: None while the screen is blanked.
    #[inline(always)]
    fn levels(&self, x: usize, y: usize) -> Option<[u32; 3]> {
        if self.blank {
            return None;
        }
        let i = y * W + x;
        let rgb = self.cursor_value(x, y).map(|c| self.cursor_rgb[c as usize])
            .or_else(|| {
                let o = self.overlay_mode[self.did_overlay[i] as usize & 31];
                let v = self.overlay[i];
                (o.on && v != 0).then(|| self.cmap[(o.cmap_base as usize + v as usize) & 0x1FFF])
            });
        Some(match rgb {
            Some(c) => [c >> 16, c >> 8, c],
            None => {
                let m = self.main_mode[self.did_main[i] as usize & 31];
                let v = self.main[i];
                if m.rgb {
                    [v, v >> 8, v >> 16]
                } else {
                    let c = self.cmap[(m.cmap_base as usize + (v & m.index_mask as u32) as usize) & 0x1FFF];
                    [c >> 16, c >> 8, c]
                }
            }
        })
    }

    /// The cursor's 2-bit value at a screen position, if the cursor covers
    /// it with a non-transparent pixel.
    #[inline]
    fn cursor_value(&self, x: usize, y: usize) -> Option<u8> {
        if !self.cursor_on {
            return None;
        }
        let (cx, cy) = (x as i32 - self.cursor_x, y as i32 - self.cursor_y);
        let size = self.cursor_size as i32;
        if !(0..size).contains(&cx) || !(0..size).contains(&cy) {
            return None;
        }
        let c = self.cursor[cy as usize * CURSOR_MAX + cx as usize];
        (c != 0).then_some(c)
    }

    #[inline]
    fn gamma_rgb(&self, r: u32, g: u32, b: u32) -> u32 {
        let lvl = |v: u32, comp: usize| self.gamma[(v & 0xFF) as usize][comp] as u32;
        0xFF00_0000 | lvl(b, 2) << 16 | lvl(g, 1) << 8 | lvl(r, 0)
    }

    /// Level `v` through the gamma table, in its place of `0x00RRGGBB` (`k` 0 red, 1 green, 2 blue).
    #[inline(always)]
    fn shade(&self, v: u32, k: usize) -> u32 {
        (self.gamma[(v & 0xFF) as usize][k] as u32) << (8 * (2 - k))
    }

    /// `pixel` as `0x00RRGGBB`, the shell's words.
    #[inline]
    fn pixel_rgb(&self, x: usize, y: usize) -> u32 {
        self.levels(x, y).map_or(0, |[r, g, b]| self.shade(r, 0) | self.shade(g, 1) | self.shade(b, 2))
    }

    /// Whether an overlay pixel of display row `y` (of `w` pixels) is set.
    fn overlaid(&self, y: usize, w: usize) -> bool {
        self.overlay[y * W..y * W + w].iter().fold(0, |a, &o| a | o) != 0
    }

    /// Whether the cursor covers part of display row `y`.
    fn cursor_row(&self, y: usize) -> bool {
        self.cursor_on && (self.cursor_y..self.cursor_y + self.cursor_size as i32).contains(&(y as i32))
    }

    /// Rows `rows` into `out` (`width` words a row) as `pixel` gives them in `0x00RRGGBB`: the main planes by run of
    /// window ID, the overlay and cursor over them as `levels` orders them. Other rows are left alone.
    pub fn compose_rows(&self, rows: std::ops::Range<usize>, out: &mut [u32]) {
        let w = self.width;
        if !super::gl::fast_paths() {
            for y in rows {
                out[y * w..(y + 1) * w].iter_mut().enumerate().for_each(|(x, o)| *o = self.pixel_rgb(x, y));
            }
            return;
        }
        let mut shades = [[0u32; 256]; 3];
        for (k, table) in shades.iter_mut().enumerate() {
            table.iter_mut().enumerate().for_each(|(v, s)| *s = self.shade(v as u32, k));
        }
        let level = |v: u32, k: usize| shades[k][(v & 0xFF) as usize];
        let colour = |c: u32| level(c >> 16, 0) | level(c >> 8, 1) | level(c, 2);
        for y in rows {
            let row = &mut out[y * w..(y + 1) * w];
            if self.blank {
                row.fill(0);
                continue;
            }
            let (did, main) = (&self.did_main[y * W..y * W + w], &self.main[y * W..y * W + w]);
            let mut x = 0;
            while x < w {
                let d = did[x] & 31;
                // The run's end, sixteen window IDs at a time while they are all `d`.
                let mut end = x;
                while end + 16 <= w && did[end..end + 16].iter().fold(true, |a, e| a & (e & 31 == d)) {
                    end += 16;
                }
                while end < w && did[end] & 31 == d {
                    end += 1;
                }
                let mode = self.main_mode[d as usize];
                let (px, o) = (&main[x..end], &mut row[x..end]);
                if mode.rgb {
                    o.iter_mut().zip(px).for_each(|(o, &v)| *o = level(v, 0) | level(v >> 8, 1) | level(v >> 16, 2));
                } else {
                    let (base, mask) = (mode.cmap_base as usize, mode.index_mask as u32);
                    o.iter_mut().zip(px).for_each(|(o, &v)| *o = colour(self.cmap[(base + (v & mask) as usize) & 0x1FFF]));
                }
                x = end;
            }
            if self.overlaid(y, w) {
                for (x, o) in row.iter_mut().enumerate() {
                    let v = self.overlay[y * W + x];
                    let mode = self.overlay_mode[self.did_overlay[y * W + x] as usize & 31];
                    if v != 0 && mode.on {
                        *o = colour(self.cmap[(mode.cmap_base as usize + v as usize) & 0x1FFF]);
                    }
                }
            }
            if self.cursor_row(y) {
                for (x, o) in row.iter_mut().enumerate() {
                    if let Some(c) = self.cursor_value(x, y) {
                        *o = colour(self.cursor_rgb[c as usize]);
                    }
                }
            }
        }
    }

    /// The whole frame into `out` (stride `OUT_STRIDE`, `height` rows of
    /// `width` pixels): `pixel` for every pixel, in three passes a row. The
    /// main planes go a span of one window ID at a time, through its mode
    /// decided once; the overlay shows over them where it is on and not 0;
    /// the cursor over both, in its own rows.
    pub fn compose(&self, out: &mut [u32]) {
        let (w, h) = (self.width, self.height);
        if self.blank {
            for y in 0..h {
                out[y * OUT_STRIDE..y * OUT_STRIDE + w].fill(0xFF00_0000);
            }
            return;
        }
        // The gamma table a channel, each entry in its byte of the pixel.
        let mut gamma = [[0u32; 256]; 3];
        for (v, g) in self.gamma.iter().enumerate() {
            for c in 0..3 {
                gamma[c][v] = (g[c] as u32) << (8 * c);
            }
        }
        // A 0x00RRGGBB colour through gamma.
        let lit = |c: u32| 0xFF00_0000 | gamma[0][(c >> 16) as usize & 0xFF] | gamma[1][(c >> 8) as usize & 0xFF] | gamma[2][c as usize & 0xFF];
        let overlay_on = self.overlay_mode.iter().any(|o| o.on);
        for y in 0..h {
            let at = y * W;
            let row = &mut out[y * OUT_STRIDE..y * OUT_STRIDE + w];
            let (main, dids) = (&self.main[at..at + w], &self.did_main[at..at + w]);
            let mut x = 0;
            while x < w {
                let did = dids[x];
                let end = x + dids[x..].iter().position(|&d| d != did).unwrap_or(w - x);
                let m = self.main_mode[did as usize & 31];
                if m.rgb {
                    for (o, &v) in row[x..end].iter_mut().zip(&main[x..end]) {
                        *o = 0xFF00_0000 | gamma[0][v as usize & 0xFF] | gamma[1][(v >> 8) as usize & 0xFF] | gamma[2][(v >> 16) as usize & 0xFF];
                    }
                } else {
                    let (base, mask) = (m.cmap_base as usize, m.index_mask as u32);
                    for (o, &v) in row[x..end].iter_mut().zip(&main[x..end]) {
                        *o = lit(self.cmap[(base + (v & mask) as usize) & 0x1FFF]);
                    }
                }
                x = end;
            }
            if overlay_on {
                let (over, dids) = (&self.overlay[at..at + w], &self.did_overlay[at..at + w]);
                for (x, &v) in over.iter().enumerate() {
                    if v != 0 {
                        let o = self.overlay_mode[dids[x] as usize & 31];
                        if o.on {
                            row[x] = lit(self.cmap[(o.cmap_base as usize + v as usize) & 0x1FFF]);
                        }
                    }
                }
            }
            let cy = y as i32 - self.cursor_y;
            if self.cursor_on && (0..self.cursor_size as i32).contains(&cy) {
                let x0 = self.cursor_x.max(0) as usize;
                let x1 = ((self.cursor_x + self.cursor_size as i32).max(0) as usize).min(w);
                for x in x0..x1 {
                    if let Some(c) = self.cursor_value(x, y) {
                        row[x] = lit(self.cursor_rgb[c as usize]);
                    }
                }
            }
        }
    }
}

/// The hardware cursor as a frame shows it.
struct Cursor {
    /// Top-left corner on screen, and the glyph's size (32 or 64).
    x: i32,
    y: i32,
    size: usize,
    /// Glyph, 2 bits a pixel (0 transparent), CURSOR_MAX x CURSOR_MAX.
    glyph: [u8; CURSOR_MAX * CURSOR_MAX],
    /// Colours of values 1..3, `0x00RRGGBB`.
    rgb: [u32; 4],
}

impl Cursor {
    /// The cursor the VC3 shows, its colours from colormap `cmap`.
    fn read(dcb: &Dcb, cmap: &[u32]) -> Option<Cursor> {
        let (x, y, size, at) = dcb.vc3.cursor()?;
        let mut c = Cursor { x, y, size, glyph: [0; CURSOR_MAX * CURSOR_MAX], rgb: [0; 4] };
        let sram = &dcb.vc3.sram;
        let words_per_row = size / 16;
        let plane_words = size * words_per_row;
        let bit = |plane: usize, row: usize, col: usize| -> u8 {
            let w = sram[(at + plane * plane_words + row * words_per_row + col / 16) & 0x7FFF];
            (w >> (15 - col % 16)) as u8 & 1
        };
        for row in 0..size {
            for col in 0..size {
                c.glyph[row * CURSOR_MAX + col] = bit(0, row, col) | bit(1, row, col) << 1;
            }
        }
        // Cursor colours sit in the colormap at the XMAP's cursor base;
        // past its end they read as white.
        let base = dcb.xmap.cursor_cmap_base();
        for k in 1..4 {
            c.rgb[k] = cmap.get(base + k).copied().unwrap_or(0xFF_FFFF);
        }
        Some(c)
    }
}

/// How a window ID's pixels are read from the pages and shown.
#[derive(Clone, Copy)]
enum Show {
    /// The low 24 planes of the main buffer's word, or the back buffer's.
    Rgb { back: bool },
    /// Half a pixel pair, through table `pair` of the frame: the index is
    /// the word shifted down and masked.
    Pair { table: usize, shift: u32, mask: u32 },
    /// A colour index: the word shifted down and masked, from `base`.
    Index { shift: u32, mask: u32, base: usize },
}

/// Compose the displayed frame straight from the pixel pages into `out`
/// (stride `OUT_STRIDE`; `0xFFBBGGRR`), with no copy of the planes between:
/// what `Frame::snapshot` and `Frame::compose` make, in one pass, for the
/// display's own frames. Each window ID's way to a colour is decided once
/// (`Show`), through tables that already hold the gamma: the colormap, and
/// each pixel-pair half that some window ID uses. A row goes a span of one
/// window ID at a time, a tile's worth of contiguous words at a go; the
/// overlay shows over it where a word of its planes is not 0; the cursor
/// over both. The pages are read while the engines draw, as the board's
/// scan-out reads them. Returns the displayed size.
pub fn compose_direct(rss: &Rss, dcb: &Dcb, out: &mut [u32]) -> (usize, usize) {
    use super::pixmem::{OVERLAY_TILE_W, TILE_W};
    let (w, h) = display_size(dcb);
    if dcb.dac.pixmask() == 0 {
        for y in 0..h {
            out[y * OUT_STRIDE..y * OUT_STRIDE + w].fill(0xFF00_0000);
        }
        return (w, h);
    }
    let (main, overlay) = scanout_buffers(rss, dcb);
    let select = dcb.xmap.buf_select();
    let back = Buffer::new(dcb.xmap.dib_pointers() >> 10, Kind::Wide, rss.reg(rss::reg::MGRAS_PP1_DRB_SIZE));
    // The gamma table a channel, each entry in its byte of the pixel.
    let mut gamma = [[0u32; 256]; 3];
    for (v, g) in dcb.dac.gamma.iter().enumerate() {
        for c in 0..3 {
            gamma[c][v] = ((g[c] >> 2) as u8 as u32) << (8 * c);
        }
    }
    // A 0x00BBGGRR pixel, and a 0x00RRGGBB colour, through gamma.
    let lit_pixel = |v: u32| 0xFF00_0000 | gamma[0][v as usize & 0xFF] | gamma[1][(v >> 8) as usize & 0xFF] | gamma[2][(v >> 16) as usize & 0xFF];
    let lit = |c: u32| 0xFF00_0000 | gamma[0][(c >> 16) as usize & 0xFF] | gamma[1][(c >> 8) as usize & 0xFF] | gamma[2][c as usize & 0xFF];
    let cmap = &dcb.cmap[0].pal;
    let mut lit_cmap = [0u32; 8192];
    for (o, &c) in lit_cmap.iter_mut().zip(cmap.iter()) {
        *o = lit(c);
    }
    // Per window ID. A pair half's table is built when an ID first needs it.
    let mut pair_tables: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
    let mut overlay_modes = [OverlayMode::default(); 32];
    let shows: [Show; 32] = std::array::from_fn(|did| {
        let mode = MainMode::of(dcb.xmap.main_mode(did as u32));
        let o = dcb.xmap.overlay_mode(did as u32);
        overlay_modes[did] = OverlayMode { on: o != 0, cmap_base: (((o >> 3) & 0x1F) * 256) as u16 };
        let b = select >> did & 1 != 0;
        match mode.pair {
            Some(pair) => {
                let table = (pair == rss::Pair::P555) as usize;
                let bits = pair.shift_b();
                if pair_tables[table].is_empty() {
                    pair_tables[table] = (0..1u32 << bits).map(|i| lit_pixel(pair.unpack(i, false) & 0xFF_FFFF)).collect();
                }
                Show::Pair { table, shift: if b { bits } else { 0 }, mask: (1 << bits) - 1 }
            }
            None if mode.rgb => Show::Rgb { back: b },
            // Colour index: B is the word's high 12 bits (`rss::ci_pixtype`).
            None => Show::Index { shift: if b { 12 } else { 0 }, mask: if b { 0xFFF & mode.index_mask as u32 } else { mode.index_mask as u32 }, base: mode.cmap_base as usize },
        }
    });
    let overlay = overlay.filter(|_| overlay_modes.iter().any(|o| o.on));
    let cursor = Cursor::read(dcb, cmap);
    let mut runs = Vec::with_capacity(64);
    let mut dids = [0u8; W];
    let mut over_dids = [0u8; W];
    let words = &rss.mem.words;
    for y in 0..h {
        let fb_y = (h - 1 - y) as u32;
        let row = &mut out[y * OUT_STRIDE..y * OUT_STRIDE + w];
        dcb.vc3.main_did_runs(y, &mut runs);
        fill_did_row(&mut dids, &mut runs);
        let mut x = 0;
        while x < w {
            let did = dids[x];
            let end = x + dids[x..w].iter().position(|&d| d != did).unwrap_or(w - x);
            let show = shows[did as usize & 31];
            let buffer = if matches!(show, Show::Rgb { back: true }) { &back } else { &main };
            // A tile's row of the span at a time: contiguous words.
            while x < end {
                let n = (end - x).min(TILE_W - x % TILE_W);
                let at = buffer.locate(x as u32, fb_y).0;
                let (dst, src) = (&mut row[x..x + n], &words[at..at + n]);
                match show {
                    Show::Rgb { .. } => {
                        for (o, &v) in dst.iter_mut().zip(src) {
                            *o = lit_pixel(v as u32);
                        }
                    }
                    Show::Pair { table, shift, mask } => {
                        let table = &pair_tables[table];
                        for (o, &v) in dst.iter_mut().zip(src) {
                            *o = table[((v as u32 >> shift) & mask) as usize];
                        }
                    }
                    Show::Index { shift, mask, base } => {
                        for (o, &v) in dst.iter_mut().zip(src) {
                            *o = lit_cmap[(base + ((v as u32 >> shift) & mask) as usize) & 0x1FFF];
                        }
                    }
                }
                x += n;
            }
        }
        if let Some(over) = &overlay {
            // Four 9-bit pixels a word (`Buffer::locate`); mostly 0.
            let mut have_dids = false;
            for x0 in (0..w).step_by(OVERLAY_TILE_W) {
                let at = over.locate(x0 as u32, fb_y).0;
                let n = (w - x0).min(OVERLAY_TILE_W);
                for (k, &word) in words[at..at + n.div_ceil(4)].iter().enumerate() {
                    if word & 0xF_FFFF_FFFF == 0 {
                        continue;
                    }
                    for j in 0..4 {
                        let (x, v) = (x0 + 4 * k + j, (word >> (9 * j)) as u8);
                        if v == 0 || x >= w {
                            continue;
                        }
                        if !have_dids {
                            have_dids = true;
                            dcb.vc3.overlay_did_runs(y, &mut runs);
                            fill_did_row(&mut over_dids, &mut runs);
                        }
                        let o = overlay_modes[over_dids[x] as usize & 31];
                        if o.on {
                            row[x] = lit_cmap[(o.cmap_base as usize + v as usize) & 0x1FFF];
                        }
                    }
                }
            }
        }
        if let Some(c) = &cursor {
            let cy = y as i32 - c.y;
            if (0..c.size as i32).contains(&cy) {
                let x0 = c.x.max(0) as usize;
                let x1 = ((c.x + c.size as i32).max(0) as usize).min(w);
                for x in x0..x1 {
                    let v = c.glyph[cy as usize * CURSOR_MAX + (x as i32 - c.x) as usize];
                    if v != 0 {
                        row[x] = lit(c.rgb[v as usize]);
                    }
                }
            }
        }
    }
    (w, h)
}

/// The buffers scanout reads: the XMAP DIB pointers' main buffer and, when
/// its pointer differs, the overlay.
pub fn scanout_buffers(rss: &Rss, dcb: &Dcb) -> (Buffer, Option<Buffer>) {
    let dib = dcb.xmap.dib_pointers();
    let drbsize = rss.reg(rss::reg::MGRAS_PP1_DRB_SIZE);
    let main = Buffer::new(dib, Kind::Wide, drbsize);
    let overlay = Buffer::new(dib >> 20, Kind::Overlay, drbsize);
    (main, (overlay.ptr != main.ptr).then_some(overlay))
}

/// The displayed size the VC3 is programmed for. Height: the scanlines in
/// the main window-ID frame table (one entry per visible line). Width: by
/// height, every IMPACT video format having its own (1280x492 stereo,
/// 1280x960 and 1920x1035 HDTV included). Only for a height not in the list,
/// the timing tables decoded with the VC2 layout, snapped to a standard
/// width; that decode is loose on the VC3 (978 for 1024, 1260 or 1680 for
/// 1280), its blanking bits not being pinned down. Before IRIX loads its
/// tables: `DEFAULT_SIZE`.
pub fn display_size(dcb: &Dcb) -> (usize, usize) {
    const WIDTHS: [usize; 7] = [640, 800, 1024, 1152, 1280, 1600, 1920];
    let lines = dcb.vc3.did_lines();
    let Some(h) = (1..=H.min(iris_display::disp::FB_MAX_H)).contains(&lines).then_some(lines) else {
        return DEFAULT_SIZE;
    };
    let w = match h {
        480 => 640,
        492 | 960 | 1024 => 1280,
        576 => 768,
        600 => 800,
        768 => 1024,
        864 => 1152,
        1035 => 1920,
        1200 => 1600,
        _ => match dcb.vc3.timing_size() {
            Some((tw, _)) => *WIDTHS.iter().min_by_key(|&&s| s.abs_diff(tw)).unwrap(),
            None => DEFAULT_SIZE.0,
        },
    };
    (w.min(W), h)
}

/// Window IDs of one display row from its VC3 runs `(first x, did)`. A row
/// with no run at x = 0 starts in window ID 0; each run lasts until the
/// next one's x (clamped to the screen); runs out of order overwrite the
/// pixels earlier ones set.
pub(super) fn fill_did_row(row: &mut [u8], runs: &mut Vec<(u16, u8)>) {
    row.fill(0);
    if runs.is_empty() || runs[0].0 != 0 {
        runs.insert(0, (0, 0));
    }
    for (k, &(x0, did)) in runs.iter().enumerate() {
        let x0 = (x0 as usize).min(W);
        let x1 = runs.get(k + 1).map_or(W, |r| (r.0 as usize).min(W));
        if x1 > x0 {
            row[x0..x1].fill(did);
        }
    }
}

/// The window IDs a row's runs show over `x0..=x1`, without painting the
/// row: the runs that reach into the range, with the part of their span
/// that is inside it. The row is painted the way [`fill_did_row`] paints
/// it — run by run, a later run overwriting an earlier one's pixels — so
/// the parts are the ones the row shows, in order along it. `f` is called
/// with the window ID of each part; the walk stops when it answers true.
pub(super) fn for_each_did_in_row(
    runs: &mut Vec<(u16, u8)>,
    x0: usize,
    x1: usize,
    mut f: impl FnMut(u8) -> bool,
) -> bool {
    if runs.is_empty() || runs[0].0 != 0 {
        runs.insert(0, (0, 0));
    }
    // The runs from the last one back: a run keeps the part of its span
    // that no later run paints over, and the later runs paint from `hi`
    // on. The parts are in order along the row, so one bound is enough.
    let mut hi = W;
    for k in (0..runs.len()).rev() {
        let a = (runs[k].0 as usize).min(W);
        let b = runs.get(k + 1).map_or(W, |r| (r.0 as usize).min(W));
        if b <= a {
            // The run paints nothing.
            continue;
        }
        let e = b.min(hi);
        if e <= a {
            // A later run paints over all of it.
            continue;
        }
        hi = a;
        // The part of it the range holds.
        let lo = a.max(x0);
        let end = e.min(x1 + 1);
        if end > lo && f(runs[k].1) {
            return true;
        }
    }
    false
}

/// The planes of a pair word the display reads for buffer `b`: those its
/// colour depends on.
fn pair_planes(pair: rss::Pair, b: bool) -> u64 {
    let shown = |w: u32| pair.unpack(w, b) & 0xFF_FFFF;
    (0..32).filter(|i| shown(1 << i) != shown(0)).fold(0, |m, i| m | 1 << i)
}

/// Whether any drawing in `marks` (`Rss::drawn`) shows in the frame the
/// display state describes: a mark shows when some pixel in its box
/// belongs to a window ID whose displayed buffer is the page it drew in
/// and reads a plane it could change. A double-buffered window's drawing
/// goes to the buffer its window ID does not show (the other page, or the
/// other half of the pixel pair), so it does not; the kernel's flip at the
/// retrace changes the display state, which is damage of its own.
pub fn marks_show(marks: &[Mark], rss: &Rss, dcb: &Dcb) -> bool {
    if marks.is_empty() {
        return false;
    }
    let (w, h) = display_size(dcb);
    let (main, _) = scanout_buffers(rss, dcb);
    let back = Buffer::new(dcb.xmap.dib_pointers() >> 10, Kind::Wide, rss.reg(rss::reg::MGRAS_PP1_DRB_SIZE));
    let select = dcb.xmap.buf_select();
    // Pages a displayed buffer runs over from its pointer: a buffer drawn
    // at another pointer inside them shares memory with it.
    let span = ((h.div_ceil(1 << main.yshift)).div_ceil(TILE_H) * main.xtiles as usize) as u32;
    let near = |a: u32, b: u32| {
        let d = a.wrapping_sub(b) & 0x3FF;
        d < span || 0x400 - d < span
    };
    // Per window ID: the page its pixels are read from, and the planes.
    let mut reads: [Option<(u32, u64)>; 32] = [None; 32];
    let mut read = |did: usize| {
        *reads[did].get_or_insert_with(|| {
            let mode = MainMode::of(dcb.xmap.main_mode(did as u32));
            let b = select >> did & 1 != 0;
            match mode.pair {
                Some(pair) => (main.ptr, pair_planes(pair, b)),
                None if !mode.rgb => (main.ptr, if b { 0xFFF000 } else { mode.index_mask as u64 }),
                None if b => (back.ptr, 0xFF_FFFF),
                None => (main.ptr, 0xFF_FFFF),
            }
        })
    };
    let mut runs = Vec::with_capacity(64);
    let screen = crate::display::Rect::new(0, 0, w as i32 - 1, h as i32 - 1);
    for m in marks {
        if m.store >> 16 != 0 {
            // The overlay planes: shown wherever they are on.
            return true;
        }
        let ptr = m.store as u32 & 0x3FF;
        let (on_main, on_back) = (ptr == main.ptr, ptr == back.ptr);
        if (!on_main && near(ptr, main.ptr)) || (!on_back && select != 0 && near(ptr, back.ptr)) {
            return true;
        }
        if !on_main && !on_back {
            // Another buffer altogether (depth, a pbuffer).
            continue;
        }
        let r = m.rect.intersect(&screen);
        if r.is_empty() {
            continue;
        }
        for fb_y in r.y0..=r.y1 {
            // The screen's top row is framebuffer row height - 1.
            dcb.vc3.main_did_runs(h - 1 - fb_y as usize, &mut runs);
            // The window IDs the row shows over the mark's box: the runs
            // that reach into it, not every pixel of the row.
            if for_each_did_in_row(&mut runs, r.x0 as usize, r.x1 as usize, |did| {
                let (page, planes) = read(did as usize & 31);
                page == ptr && planes & m.planes != 0
            }) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::plain;

    struct Rnd(u64);

    impl Rnd {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) % n
        }
    }

    /// Random state for a `w` x `h` picture: window-ID runs (some IDs past 31), colour index and RGB modes,
    /// overlay rows that are empty or not, a cursor that may cover the rows, a blanked screen now and then.
    fn random_frame(f: &mut Frame, r: &mut Rnd, w: usize, h: usize) {
        (f.width, f.height) = (w, h);
        f.gamma.iter_mut().for_each(|g| *g = [r.below(256) as u8, r.below(256) as u8, r.below(256) as u8]);
        f.cmap.iter_mut().for_each(|c| *c = r.below(1 << 24) as u32);
        for m in f.main_mode.iter_mut() {
            *m = MainMode { rgb: r.below(2) == 0, cmap_base: r.below(0x2000) as u16, index_mask: [0xFF, 0xFFF][r.below(2) as usize], pair: None };
        }
        for o in f.overlay_mode.iter_mut() {
            *o = OverlayMode { on: r.below(3) != 0, cmap_base: r.below(0x2000) as u16 };
        }
        for y in 0..h {
            let (mut x, row) = (0, y * W);
            while x < w {
                let (run, did) = (1 + r.below(40) as usize, r.below(48) as u8);
                (x..(x + run).min(w)).for_each(|i| f.did_main[row + i] = did);
                x += run;
            }
            let overlaid = r.below(3) == 0;
            for x in 0..w {
                f.main[row + x] = r.below(1 << 32) as u32;
                f.did_overlay[row + x] = r.below(40) as u8;
                f.overlay[row + x] = if overlaid && r.below(6) == 0 { 1 + r.below(255) as u8 } else { 0 };
            }
        }
        f.blank = r.below(8) == 0;
        f.cursor_on = r.below(2) == 0;
        (f.cursor_x, f.cursor_y, f.cursor_size) = (r.below(w as u64 + 20) as i32 - 10, r.below(h as u64 + 10) as i32 - 5, [32, 64][r.below(2) as usize]);
        f.cursor.iter_mut().for_each(|c| *c = r.below(4) as u8);
        f.cursor_rgb = [0, r.below(1 << 24) as u32, r.below(1 << 24) as u32, r.below(1 << 24) as u32];
    }

    /// Composed rows are each pixel as `pixel` and the shell's byte order give it, over random frames (blanked or
    /// not, with overlay pixels and a cursor on some rows): the whole picture is compared.
    #[test]
    fn composed_rows_are_the_pixels_one_at_a_time() {
        let mut f = plain::boxed_zeroed::<Frame>();
        let mut r = Rnd(0x1234_5678_9ABC_DEF1);
        let (mut overlaid, mut cursored) = (0, 0);
        for trial in 0..150 {
            let (w, h) = (1 + r.below(150) as usize, 1 + r.below(70) as usize);
            random_frame(&mut f, &mut r, w, h);
            let mut shown = vec![0u32; w * h];
            f.compose_rows(0..h, &mut shown);
            for y in 0..h {
                overlaid += f.overlaid(y, w) as usize;
                cursored += f.cursor_row(y) as usize;
            }
            let want: Vec<u32> = (0..h).flat_map(|y| (0..w).map(move |x| (y, x))).map(|(y, x)| {
                let p = f.pixel(x, y);
                (p & 0xFF) << 16 | p & 0xFF00 | (p >> 16) & 0xFF
            }).collect();
            assert!(shown == want, "trial {trial}: {w}x{h} differs at {:?}", (0..w * h).find(|&i| shown[i] != want[i]).map(|i| (i % w, i / w)));
        }
        assert!(overlaid > 500 && cursored > 500, "reach: {overlaid} rows with overlay pixels, {cursored} with the cursor");
    }

    /// A range of rows writes those rows alone.
    #[test]
    fn composed_rows_leave_the_others_alone() {
        let mut f = plain::boxed_zeroed::<Frame>();
        let mut r = Rnd(0x7777_1111_5555_3333);
        random_frame(&mut f, &mut r, 90, 30);
        let mut shown = vec![0xDEAD_BEEFu32; 90 * 30];
        f.compose_rows(7..19, &mut shown);
        assert!(shown[..7 * 90].iter().chain(&shown[19 * 90..]).all(|&p| p == 0xDEAD_BEEF));
        assert!(shown[7 * 90..19 * 90].iter().all(|&p| p < 1 << 24), "composed words are 0x00RRGGBB");
    }

    /// The buffer-select pass is a no-op when it says it does not matter: with no window ID showing buffer B and
    /// no pixel-pair mode, it leaves every pixel as it is; with either, it changes some.
    /// The window IDs a row's runs show over a range are the ones the
    /// painted row holds there: the walk names every one of them, and
    /// names no other.
    #[test]
    fn the_run_walk_agrees_with_the_painted_row() {
        let cases: [&[(u16, u8)]; 7] = [
            &[],
            &[(0, 3)],
            &[(0, 3), (100, 4), (200, 5)],
            &[(100, 4), (200, 5)],
            &[(0, 1), (0, 2)],
            &[(200, 5), (100, 4)],
            &[(0, 7), (W as u16 - 1, 8)],
        ];
        for runs in cases {
            let mut painted = [0u8; W];
            let mut walk = runs.to_vec();
            fill_did_row(&mut painted, &mut walk);
            for x0 in [0usize, 1, 63, 64, 99, 100, 150, 199, 200, W - 2, W - 1] {
                for x1 in [x0, (x0 + 7).min(W - 1), (x0 + 64).min(W - 1), W - 1] {
                    let named: Vec<u8> = {
                        let mut seen = Vec::new();
                        let mut walk = runs.to_vec();
                        for_each_did_in_row(&mut walk, x0, x1, |did| {
                            seen.push(did);
                            false
                        });
                        seen
                    };
                    // Every window ID the painted row holds in the range is
                    // named, and every name is one the row holds there.
                    for x in x0..=x1 {
                        assert!(
                            named.contains(&painted[x]),
                            "{runs:?} at {x0}..={x1}: {} not named",
                            painted[x]
                        );
                    }
                    for did in named {
                        assert!(
                            painted[x0..=x1].contains(&did),
                            "{runs:?} at {x0}..={x1}: {did} named but not shown"
                        );
                    }
                }
            }
        }
    }

    /// `compose` is `pixel` for every pixel: over window-ID spans of every
    /// mode, overlay pixels on and off, and a cursor half off each edge.
    #[test]
    fn compose_matches_the_pixel_reference() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 16) as u32
        };
        for trial in 0..24 {
            let mut f = plain::boxed_zeroed::<Frame>();
            (f.width, f.height) = (300 + (rnd() % 40) as usize, 80);
            for did in 0..32 {
                f.main_mode[did] = MainMode { rgb: rnd() % 2 == 0, cmap_base: ((rnd() % 32) * 256) as u16, index_mask: if rnd() % 2 == 0 { 0xFF } else { 0xFFF }, pair: None };
                f.overlay_mode[did] = OverlayMode { on: trial % 3 != 0 && rnd() % 2 == 0, cmap_base: ((rnd() % 32) * 256) as u16 };
            }
            for y in 0..f.height {
                // Runs of a window ID, a few pixels to the whole row.
                let (mut x, row) = (0, y * W);
                while x < f.width {
                    let n = (1 + rnd() as usize % if rnd() % 4 == 0 { 400 } else { 20 }).min(f.width - x);
                    let (dm, dov) = ((rnd() % 32) as u8, (rnd() % 32) as u8);
                    for i in row + x..row + x + n {
                        f.did_main[i] = dm;
                        f.did_overlay[i] = dov;
                        f.main[i] = rnd() & 0xFF_FFFF;
                        f.overlay[i] = if rnd() % 5 == 0 { rnd() as u8 } else { 0 };
                    }
                    x += n;
                }
            }
            for c in f.cmap.iter_mut() {
                *c = rnd() & 0xFF_FFFF;
            }
            for g in f.gamma.iter_mut() {
                *g = [rnd() as u8, rnd() as u8, rnd() as u8];
            }
            f.blank = trial == 23;
            f.cursor_on = trial % 2 == 0;
            f.cursor_size = if trial % 4 == 0 { 64 } else { 32 };
            (f.cursor_x, f.cursor_y) = [(-10, -10), (290, 60), (100, 20), (f.width as i32 - 5, 75)][trial / 2 % 4];
            for c in f.cursor.iter_mut() {
                *c = (rnd() % 4) as u8;
            }
            f.cursor_rgb = [0, rnd() & 0xFF_FFFF, rnd() & 0xFF_FFFF, rnd() & 0xFF_FFFF];
            let mut out = vec![0x5555_5555u32; OUT_STRIDE * f.height];
            f.compose(&mut out);
            for y in 0..f.height {
                for x in 0..f.width {
                    assert_eq!(out[y * OUT_STRIDE + x], f.pixel(x, y), "trial {trial}: ({x}, {y})");
                }
                assert_eq!(out[y * OUT_STRIDE + f.width], 0x5555_5555, "trial {trial}: row {y} past the width");
            }
        }
    }

    /// `compose_direct` makes the frame `snapshot` and `compose` make, pixel
    /// for pixel, over random pixel memory and random display state:
    /// window-ID tables (runs out of order, past the edge, rows with none),
    /// every main format (colour index, RGB, both pixel-pair layouts),
    /// buffer selects, overlays, colormap blocks, gamma, blanking, cursors,
    /// one and two raster engines.
    #[test]
    fn the_direct_compose_is_the_snapshot_s() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 >> 12;
                self.0 ^= self.0 << 25;
                self.0 ^= self.0 >> 27;
                self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
            }
            fn u32(&mut self) -> u32 {
                (self.next() >> 32) as u32
            }
            fn below(&mut self, n: u64) -> u64 {
                self.next() % n.max(1)
            }
            fn chance(&mut self, p: f64) -> bool {
                (self.next() >> 11) as f64 / (1u64 << 53) as f64 <= p
            }
        }
        let mut rng = Rng(0x5CA2_0002);
        let mut r = Rss::new_boxed();
        for w in r.mem.words.iter_mut() {
            *w = rng.next();
        }
        let mut dcb = plain::boxed_zeroed::<Dcb>();
        dcb.init([0, 0], [0, 0]);
        let mut snap = plain::boxed_zeroed::<Frame>();
        let mut want = vec![0u32; OUT_STRIDE * H];
        let mut got = vec![0u32; OUT_STRIDE * H];
        for trial in 0..12 {
            r.write(rss::reg::MGRAS_PP1_DRB_SIZE, (rng.chance(0.5) as u32) << 6 | (5 + rng.below(3) as u32) << 2 | 2, false);
            for did in 0..32 {
                let format = match rng.below(6) {
                    0 => 1,
                    1 => 2,
                    2 => 5,
                    3 => 7,
                    4 => 0x15,
                    _ => rng.below(32) as u32,
                };
                let overlay = if rng.chance(0.5) { 0 } else { (rng.below(32) as u32) << 3 | (1 + rng.below(7) as u32) };
                dcb.xmap.set_modes(did, format | (rng.below(32) as u32) << 5, overlay);
            }
            let page = |rng: &mut Rng| rng.below(1024) as u32;
            let (a, b) = (page(&mut rng), page(&mut rng));
            let o = if rng.chance(0.2) { a } else { page(&mut rng) };
            dcb.xmap.set_scanout(rng.u32(), a | b << 10 | o << 20, rng.u32());
            for c in dcb.cmap[0].pal.iter_mut() {
                *c = rng.u32() & 0xFF_FFFF;
            }
            for gm in dcb.dac.gamma.iter_mut() {
                *gm = [0, 1, 2].map(|_| rng.below(1024) as u16);
            }
            dcb.dac.set_pixmask(if trial == 11 { 0 } else { 0xFF });
            // Window-ID tables: frame tables at 0 (main) and 0x800
            // (overlay), 32 line tables from 0x2000 the rows share.
            let h = if rng.chance(0.5) { 1024 } else { 768 };
            let vc3 = &mut dcb.vc3;
            vc3.regs[4] = 0;
            vc3.regs[5] = 0x800;
            for k in 0..32usize {
                let base = 0x2000 + 64 * k;
                let n = rng.below(10) as usize;
                for e in 0..n {
                    let x = if rng.chance(0.1) { 1300 + rng.below(800) as u16 } else if e == 0 && rng.chance(0.5) { 0 } else { rng.below(1300) as u16 };
                    vc3.sram[base + e] = x << 5 | rng.below(32) as u16;
                }
                vc3.sram[base + n] = 0x7FF << 5;
            }
            for y in 0..h {
                vc3.sram[y] = 0x2000 + 64 * rng.below(32) as u16;
                vc3.sram[0x800 + y] = if rng.chance(0.05) { 0xFFFF } else { 0x2000 + 64 * rng.below(32) as u16 };
            }
            vc3.sram[h] = 0xFFFF;
            // A cursor, mostly.
            vc3.regs[0x1D] = if rng.chance(0.8) { 3 | if rng.chance(0.5) { 8 } else { 0 } } else { 0 };
            vc3.regs[1] = 0x6000;
            vc3.regs[2] = rng.below(1400) as u16;
            vc3.regs[3] = rng.below(1100) as u16;
            for w in vc3.sram[0x6000..0x6200].iter_mut() {
                *w = rng.u32() as u16;
            }
            snap.snapshot(&r, &dcb);
            snap.compose(&mut want);
            got.fill(0x5555_5555);
            assert_eq!(compose_direct(&r, &dcb, &mut got), (snap.width, snap.height), "trial {trial}: size");
            for y in 0..snap.height {
                for x in 0..snap.width {
                    let i = y * OUT_STRIDE + x;
                    assert_eq!(got[i], want[i], "trial {trial}: ({x}, {y}), window ID {}", snap.did_main[y * W + x]);
                }
                assert_eq!(got[y * OUT_STRIDE + snap.width], 0x5555_5555, "trial {trial}: row {y} past the width");
            }
        }
    }

    /// The snapshot as a window ID's BUF_SELECT bit or a pixel-pair mode shows the planes: buffer B for a selected
    /// window ID, a pair's half for a pair mode, and the plain pixel of buffer A for neither.
    #[test]
    fn snapshot_applies_the_buffer_select_pass() {
        use super::super::dcb::Dcb;
        use super::super::pixmem::{Buffer, Kind};
        let mut rss = Rss::new_boxed();
        let drb = rss.reg(rss::reg::MGRAS_PP1_DRB_SIZE);
        // Display row 3 is framebuffer row 1020 of the 1280x1024 screen the tables below name.
        let (a, b) = (Buffer::new(0x240, Kind::Wide, drb), Buffer::new(0x241, Kind::Wide, drb));
        rss.mem.put(&a, 5, 1020, 0x11_2233);
        rss.mem.put(&b, 5, 1020, 0x44_5566);
        let mut f = plain::boxed_zeroed::<Frame>();
        let mut shown = |did: u16, mode: u32, select: u32| {
            let mut dcb = plain::boxed_zeroed::<Dcb>();
            dcb.xmap.set_modes(did as u32, mode, 0);
            dcb.xmap.set_scanout(select, 0x240 | 0x241 << 10, 0);
            dcb.vc3.regs[4] = 0;
            (0..1024).for_each(|y| dcb.vc3.sram[y] = 0x4000);
            (dcb.vc3.sram[1024], dcb.vc3.sram[0x4000], dcb.vc3.sram[0x4001]) = (0xFFFF, did, 0x7FF << 5);
            f.snapshot(&rss, &dcb);
            assert_eq!((f.width, f.height, f.did_main[3 * W + 5]), (1280, 1024, did as u8));
            f.main[3 * W + 5]
        };
        assert_eq!(shown(1, 4, 0), 0x11_2233, "buffer A");
        assert_eq!(shown(1, 4, 1 << 1), 0x44_5566, "buffer B for window ID 1");
        assert_eq!(shown(1, 4, 1 << 2), 0x11_2233, "window ID 2 selected, not 1");
        assert_eq!(shown(0, 4, 1), 0x44_5566, "buffer B for window ID 0");
        assert_eq!(shown(17, 4, 1 << 17), 0x44_5566, "buffer B for window ID 17, past the low half of the bits");
        assert_eq!(shown(17, 4, 1 << 1), 0x11_2233, "window ID 1 selected, not 17");
        assert_eq!(shown(1, 5, 0), rss::Pair::P444.unpack(0x11_2233, false) & 0xFF_FFFF, "a 4:4:4 pair");
        assert_ne!(rss::Pair::P444.unpack(0x11_2233, false) & 0xFF_FFFF, 0x11_2233);
    }

    /// A window ID in index mode (XMAP format 1 or 3) shows every word through its map, whatever stored it: a 4-byte
    /// copy leaves direct-colour words (index 0x14 as 0x000f0f14, stale high bytes) in an index window's planes. A
    /// selected deep window ID in index mode shows the word's bank 1 through the map, not buffer B's deep slot.
    ///
    /// QEMU: dma-copy-keeps-ci8-window-colours, dma-copy-keeps-ci12-window-colours, gl-index-mode-ignores-the-deep-slot.
    #[test]
    fn index_modes_show_a_direct_colour_word_through_the_map_and_ignore_the_deep_slot() {
        use super::super::dcb::Dcb;
        use super::super::pixmem::{Buffer, Kind};
        let mut rss = Rss::new_boxed();
        let drb = rss.reg(rss::reg::MGRAS_PP1_DRB_SIZE);
        let (a, b) = (Buffer::new(0x240, Kind::Wide, drb), Buffer::new(0x241, Kind::Wide, drb));
        let mut f = plain::boxed_zeroed::<Frame>();
        let mut out = vec![0u32; OUT_STRIDE * H];
        // Display row 3, column 5, of the 1280x1024 screen the tables name, as a grey the map holds at `entry`.
        let mut shown = |did: u16, mode: u32, select: u32, entry: usize, word: u32, deep: u32| {
            rss.mem.put(&a, 5, 1020, word as u64);
            rss.mem.put(&b, 5, 1020, deep as u64);
            let mut dcb = plain::boxed_zeroed::<Dcb>();
            dcb.xmap.set_modes(did as u32, mode, 0);
            dcb.xmap.set_scanout(select, 0x240 | 0x241 << 10, 0);
            dcb.cmap[0].pal[entry] = 0xAA_AAAA;
            dcb.vc3.regs[4] = 0;
            (0..1024).for_each(|y| dcb.vc3.sram[y] = 0x4000);
            (dcb.vc3.sram[1024], dcb.vc3.sram[0x4000], dcb.vc3.sram[0x4001]) = (0xFFFF, did, 0x7FF << 5);
            f.snapshot(&rss, &dcb);
            f.blank = false;
            f.gamma.iter_mut().enumerate().for_each(|(i, g)| *g = [i as u8; 3]);
            f.compose(&mut out);
            out[3 * OUT_STRIDE + 5]
        };
        // The X server's 8-bit windows: mode 0x601 and 0x621 (maps 16 and 17), index 0x14 under stale high bytes.
        assert_eq!(shown(0, 0x601, 0, 0x1000 + 0x14, 0x000f_0f14, 0), 0xFFAA_AAAA);
        assert_eq!(shown(1, 0x621, 0, 0x1100 + 0x14, 0x00c1_c114, 0), 0xFFAA_AAAA);
        // Its 12-bit window, mode 0x403 (map 0): all twelve bits index.
        assert_eq!(shown(8, 0x403, 0, 0xf14, 0x000f_0f14, 0), 0xFFAA_AAAA);
        // A selected index window shows bank 1 (the word's high twelve bits), not buffer B.
        assert_eq!(shown(14, 0x601, 1 << 14, 0x1000 + 0x14, 0x0001_4005, 0x00FF_00FF), 0xFFAA_AAAA);
    }
}
