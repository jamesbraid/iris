//! The seam between what draws into the pixel store and the store itself.
//!
//! A writer describes what it draws as a `StoreOp` and hands it to `Store::apply`. A reader that is
//! about to look at the words of a region calls `Store::observe` first, then reads. The store is the
//! only owner of the pixel words, so a store that keeps them somewhere else (device memory, with a
//! host copy made current by `observe`) can take the same calls.
//!
//! There are two arms. `Cpu` is `PixelStore`: `apply` runs the op at once on the calling thread and
//! `observe` returns at once. Three kinds of user stay on the CPU store through `Store::cpu`: the
//! tile workers that rasterise triangles, the display that composes the planes, and the checks that
//! read the words before a write to decide whether to draw it at all. `Gpu` (`back::gpu`) keeps
//! the planes in device memory behind a `PixelStore` mirror: `cpu` returns the mirror, and
//! `observe` is what makes a region of it current. Ops the GPU kernels do not run yet run on the
//! mirror and are put back (see `back::gpu`).

use super::layout::wide;
use super::{PixelStore, WordArray, DID_PLANE};
use crate::dev::kona::back::raster::ops::ownership_plane;
use crate::dev::kona::defs::pixel::{ACCUM, ACCUM_ADD, ACCUM_LOAD, ACCUM_MULT};
use crate::dev::kona::back::gl::pixels as gl_pixels;
use crate::dev::kona::back::raster::setup::TriJob;
use crate::dev::kona::back::raster::{pixel, ClearReq, DrawState, Rect};
use crate::dev::kona::back::tiles::{ClearJob, RasterJob};
use crate::dev::kona::back::x::fill::{self as x_fill, Box4, Plan};
use crate::dev::kona::back::x::pixel::{self as x_pixel, Conv, Geo, Setup};
use std::ops::Range;

/// Proof that no tile worker is running, which resetting or refilling a whole array needs. Whoever
/// has just drained the back end's tiles makes it.
#[derive(Clone, Copy)]
pub struct Drained(());

impl Drained {
    /// # Safety
    ///
    /// No tile worker is running and none starts until the op made with this token has been applied.
    pub unsafe fn assume() -> Drained {
        Drained(())
    }
}

/// One thing a writer does to the pixel words.
pub enum StoreOp<'a> {
    /// Set the pixel (`x`, `y`) of `word` to `value`; nothing if it is off the managed area.
    Plot { word: usize, x: i64, y: i64, value: u32 },
    /// Fill the box with corners (`x1`, `y1`) and (`x2`, `y2`) by the fill rule (`raster::lit`),
    /// clipped to the managed area.
    FillBox { word: usize, x1: i64, y1: i64, x2: i64, y2: i64, value: u32 },
    /// Set the pixels of a bitmap whose bits are set, most significant bit first, row-major,
    /// `width` bits a row, its row 0 at `y0` and its column 0 at `x0`.
    Bitmap { word: usize, x0: i64, y0: i64, width: u32, height: u32, bits: &'a [u32], value: u32 },
    /// A triangle under the draw state `ds`, drawn at once. The tile workers do this on the CPU
    /// arm; the GPU arm queues it.
    Tri { ds: &'a DrawState, job: &'a TriJob },
    /// A clear under the draw state `ds`, drawn at once.
    Clear { ds: &'a DrawState, req: &'a ClearReq },
    /// An X server fill of the clipped box `b` under the request's plan.
    XFill { plan: &'a Plan<'a>, b: Box4, spans: &'a mut Vec<(i64, i64)> },
    /// An X server image (pixel write) under the plan; `words` are the rows as sent.
    XImage { plan: &'a Plan<'a>, kind: u8, conv: &'a Conv, geo: &'a Geo, words: &'a [u32], spans: &'a mut Vec<(i64, i64)>, pad: &'a mut Vec<u32> },
    /// The writing half of an X server copy area (the plan's word to itself), after the caller has
    /// checked that the words fit. `rect` is source and destination corners (sx, sy, dx, dy).
    XCopy { plan: &'a Plan<'a>, setup: &'a Setup, rect: [i64; 4], spans: &'a mut Vec<(i64, i64)>, row: &'a mut Vec<u32> },
    /// One accumulation operation over the window the draw state names, as `passes` (an operation
    /// and its value each). `colour` is the word the operation reads its source from, or under
    /// `ds.colour_wide` the buffer number (as `ds.colour` holds them).
    Accumulate { ds: &'a DrawState, accumulation: Range<u32>, colour: Option<usize>, passes: &'a [(u32, f32)] },
    /// glClear of the accumulation words: word `first + k` goes to `values[k]` (float bits), under
    /// ownership and the clip rectangle.
    ClearAccumulation { ds: &'a DrawState, first: u32, values: &'a [u32] },
    /// Fragments of glDrawPixels, glCopyPixels or glBitmap in a `w` by `h` rectangle from window pixel (`x0`, `y0`),
    /// through the operations after ownership; `gl::pixels::frags_cpu` says what `data` holds.
    Frags { ds: &'a DrawState, x0: i64, y0: i64, w: usize, h: usize, kind: u8, data: &'a [u32] },
    /// Zero every array.
    Reset(Drained),
    /// Fill the whole array of `word` from `words` (a saved store).
    Restore { word: usize, words: &'a [u32], drained: Drained },
}

/// What an applied op did, for the counters of the caller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Pixels an accumulation operation or clear visited.
    pub fragments: u64,
}

/// The pixel store, whatever holds the words.
pub enum Store {
    Cpu(PixelStore),
    #[cfg(feature = "wgpu")]
    Gpu(super::super::gpu::GpuStore),
}

impl Store {
    /// A store with `tex` as its texture memory, on the CPU.
    pub fn with_texture(width: u32, height: u32, tex: super::texture::TextureStore) -> Store {
        Store::Cpu(PixelStore::with_texture(width, height, tex))
    }

    /// A store with `tex` as its texture memory whose planes live on `gpu`.
    #[cfg(feature = "wgpu")]
    pub fn with_gpu(gpu: std::sync::Arc<crate::wgpu::Gpu>, width: u32, height: u32, tex: super::texture::TextureStore) -> Result<Store, String> {
        let device = gpu.clone();
        super::super::gpu::GpuStore::new(gpu, width, height, tex).map(|g| {
            g.mirror().on_fault(move |m| device.fail(m));
            Store::Gpu(g)
        })
    }

    /// A store for tests.
    #[cfg(test)]
    pub fn new(width: u32, height: u32) -> Store {
        Store::Cpu(PixelStore::new(width, height))
    }

    /// Write word `w` of pixel (`x`, `y`) as `PixelStore::write` does, and on the GPU arm put it
    /// on the GPU. For tests that set up planes the seam has no op for.
    #[cfg(test)]
    pub fn write(&self, x: u32, y: u32, w: usize, value: u32) -> bool {
        #[cfg(feature = "wgpu")]
        let held = if let Store::Gpu(g) = self { Some(g.bracket(&[w], Rect { x0: x as i32, y0: y as i32, x1: x as i32 + 1, y1: y as i32 + 1 })) } else { None };
        let ok = self.cpu().write(x, y, w, value);
        #[cfg(feature = "wgpu")]
        if let (Some(h), true) = (&held, ok) {
            h.wrote();
        }
        ok
    }

    /// The CPU store: the words themselves, or on the GPU arm the mirror, current only where
    /// `observe` made it so. For the tile workers, the display and the checks that read before they
    /// write, and for the allocation, flags and texture memory the seam does not carry.
    #[inline]
    pub fn cpu(&self) -> &PixelStore {
        match self {
            Store::Cpu(s) => s,
            #[cfg(feature = "wgpu")]
            Store::Gpu(g) => g.mirror(),
        }
    }

    /// Whether the planes live on the GPU.
    #[inline]
    pub fn is_gpu(&self) -> bool {
        match self {
            Store::Cpu(_) => false,
            #[cfg(feature = "wgpu")]
            Store::Gpu(_) => true,
        }
    }

    /// Make a region of the words of `word` ready to read through `cpu`. Nothing to do while the
    /// words live in host memory.
    #[inline]
    pub fn observe(&self, word: usize, r: Rect) {
        match self {
            Store::Cpu(_) => {
                let _ = (word, r);
            }
            #[cfg(feature = "wgpu")]
            Store::Gpu(g) => g.observe(word, r),
        }
    }

    /// Submit the GPU's open batch and wait for the GPU to finish what it holds; nothing on the CPU arm.
    pub fn sync_gpu(&self) -> Result<(), String> {
        match self {
            Store::Cpu(_) => Ok(()),
            #[cfg(feature = "wgpu")]
            Store::Gpu(g) => g.sync(),
        }
    }

    /// What the GPU arm has done (`gpu::Stats`); None on the CPU arm.
    #[cfg(feature = "wgpu")]
    pub fn gpu_stats(&self) -> Option<(super::super::gpu::Stats, u64)> {
        match self {
            Store::Cpu(_) => None,
            Store::Gpu(g) => Some((g.stats(), g.copies_refused())),
        }
    }

    /// `observe` of the whole managed area of every allocated word position.
    pub fn observe_all(&self) {
        if !self.is_gpu() {
            return;
        }
        let s = self.cpu();
        let r = Rect { x0: 0, y0: 0, x1: s.width() as i32, y1: s.height() as i32 };
        s.allocated().into_iter().for_each(|w| self.observe(w, r));
    }

    /// Get ready for the destination check of an X request over `boxes` (X coordinates, clipped),
    /// which reads the words through `cpu` and refuses when one is wider than the target. True: the
    /// store has shown that none can be, and the check may be skipped. Otherwise the words are
    /// current and the check should run. The CPU arm never skips.
    #[inline]
    pub fn settle(&self, plan: &x_fill::Plan<'_>, back: Option<&x_fill::Plan<'_>>, boxes: impl Iterator<Item = x_fill::Box4> + Clone) -> bool {
        match self {
            Store::Cpu(_) => {
                let _ = (plan, back, boxes);
                false
            }
            #[cfg(feature = "wgpu")]
            Store::Gpu(g) => {
                let mask = plan.width_mask();
                let words = || std::iter::once(plan).chain(back);
                if boxes.clone().all(|b| words().all(|p| g.proven(p.word(), p.store_rect(b), mask))) {
                    return true;
                }
                for b in boxes {
                    words().for_each(|p| g.observe(p.word(), p.store_rect(b)));
                }
                false
            }
        }
    }

    /// Copy the plane at `word` into `dst` at `at` bytes, on the device, and say so. False on the
    /// CPU arm and for a plane that lives in the mirror alone (overlay and popup): the caller
    /// reads `cpu`. A plane nothing has drawn into copies as zeros.
    #[cfg(feature = "wgpu")]
    pub fn copy_plane(&self, word: usize, dst: &wgpu::Buffer, at: u64) -> bool {
        match self {
            Store::Cpu(_) => false,
            Store::Gpu(g) => g.copy_plane(word, dst, at),
        }
    }

    /// What the GPU arm has done, as a line for the monitor; None on the CPU arm.
    pub fn gpu_report(&self) -> Option<String> {
        match self {
            Store::Cpu(_) => None,
            #[cfg(feature = "wgpu")]
            Store::Gpu(g) => {
                let (s, refused) = (g.stats(), g.copies_refused());
                Some(format!(
                    "{} records, {} batches; {} observes ({} from the mirror), {} read-backs of {} words; width checks {} proven, {} not; {} copies ({} refused); {} ops on the CPU, {} words put back",
                    s.records, s.flushes, s.observes, s.hits, s.readbacks, s.readback_words, s.proven, s.unproven, s.copies, refused, s.cpu_ops, s.uploaded_words
                ))
            }
        }
    }

    /// Whether `apply(XCopy)` checks the widths of the words itself, so the caller need not read
    /// them first. The copy of `clips` clip rectangles within `word`.
    #[inline]
    pub fn takes_copy(&self, word: usize, clips: usize) -> bool {
        match self {
            Store::Cpu(_) => {
                let _ = (word, clips);
                false
            }
            #[cfg(feature = "wgpu")]
            Store::Gpu(_) => super::super::gpu::takes_copy(word, clips),
        }
    }

    /// Do `op`. Whoever hands in an op has made every queued raster job finish first (`raster::fence`).
    pub fn apply(&self, op: StoreOp<'_>) -> Applied {
        match self {
            Store::Cpu(_) => self.apply_cpu(op),
            #[cfg(feature = "wgpu")]
            Store::Gpu(g) => {
                use super::super::gpu::Route;
                if wide_op(&op) {
                    // The GPU kernels write 8-bit colour words; a 12-bit window is a fault, not a CPU draw.
                    g.mirror().raise("kona: a 12-bit window is not supported on the GPU arm");
                    return Applied::default();
                }
                match g.route(&op) {
                    Route::Done => Applied::default(),
                    Route::Counted(fragments) => Applied { fragments },
                    Route::Cpu(planes, r) => {
                        let b = g.bracket(&planes, r);
                        b.wrote();
                        self.apply_cpu(op)
                    }
                    Route::Reset => {
                        g.reset();
                        self.apply_cpu(op)
                    }
                    Route::Restore(word) => {
                        let done = self.apply_cpu(op);
                        let m = g.mirror();
                        g.upload(word, Rect { x0: 0, y0: 0, x1: m.width() as i32, y1: m.height() as i32 });
                        done
                    }
                }
            }
        }
    }

    /// Do `op` on the words `cpu` returns.
    fn apply_cpu(&self, op: StoreOp<'_>) -> Applied {
        let s = self.cpu();
        let mut done = Applied::default();
        match op {
            StoreOp::Plot { word, x, y, value } => plot(s, word, x, y, value),
            StoreOp::FillBox { word, x1, y1, x2, y2, value } => fill_box(s, word, x1, y1, x2, y2, value),
            StoreOp::Bitmap { word, x0, y0, width, height, bits, value } => bitmap(s, word, x0, y0, width, height, bits, value),
            StoreOp::Tri { ds, job } => pixel::run(s, &RasterJob::Tri(*job), ds, Rect { x0: 0, y0: 0, x1: s.width() as i32, y1: s.height() as i32 }),
            StoreOp::Clear { ds, req } => pixel::run(s, &RasterJob::Clear(ClearJob { req: *req, state: 0 }), ds, Rect { x0: 0, y0: 0, x1: s.width() as i32, y1: s.height() as i32 }),
            StoreOp::XFill { plan, b, spans } => {
                x_fill::draw(plan, b, spans);
                mark(s, plan.store_rect(b));
            }
            StoreOp::XImage { plan, kind, conv, geo, words, spans, pad } => {
                x_pixel::draw_by_op(plan, kind, conv, geo, words, spans, pad);
                if let Some(r) = x_pixel::image_rect(plan, geo) {
                    mark(s, r);
                }
            }
            StoreOp::XCopy { plan, setup, rect, spans, row } => {
                x_pixel::copy_write(plan, setup, rect, spans, row);
                if let Some(r) = x_pixel::copy_rect(plan, setup, rect) {
                    mark(s, r);
                }
            }
            StoreOp::Accumulate { ds, accumulation, colour, passes } => {
                done.fragments = if ds.colour_wide { accumulate_wide(s, ds, accumulation, colour, passes) } else { gl_pixels::accumulate_cpu(self, ds, accumulation, colour, passes) }
            }
            StoreOp::ClearAccumulation { ds, first, values } => done.fragments = gl_pixels::clear_accumulation_cpu(self, ds, first, values),
            StoreOp::Frags { ds, x0, y0, w, h, kind, data } => {
                done.fragments = match s.bands().and_then(|b| b.frags(ds, x0, y0, w, h, kind, data)) {
                    Some(n) => n,
                    None => gl_pixels::frags_cpu(self, ds, x0, y0, w, h, kind, data),
                }
            }
            StoreOp::Reset(_) => {
                // SAFETY: the op's token says no tile worker runs.
                unsafe { s.reset() }
            }
            StoreOp::Restore { word, words, .. } => {
                s.ensure(word);
                if let Some(a) = s.array(word) {
                    // SAFETY: the array holds `entries` words, which `words` is at most.
                    words.iter().take(a.len()).enumerate().for_each(|(i, &v)| unsafe { a.store(i, v) });
                }
            }
        }
        done
    }
}

#[cfg(test)]
impl std::ops::Deref for Store {
    type Target = PixelStore;

    /// Tests read the words they drew without an `observe`; production code goes through `cpu`.
    /// On the GPU arm the words are made current here, so a test written for the CPU arm reads the
    /// same.
    fn deref(&self) -> &PixelStore {
        self.observe_all();
        self.cpu()
    }
}

/// `gl_pixels::accumulate_cpu` for a 12-bit window: the source is buffer `colour` and a return goes to the
/// draw buffers, both as 12-bit components over `ds.colour_base`. The four accumulation words are a
/// component each, alpha last (one a layout lacks reads 1.0 and is not written).
fn accumulate_wide(s: &PixelStore, ds: &DrawState, accumulation: Range<u32>, colour: Option<usize>, passes: &[(u32, f32)]) -> u64 {
    accumulation.clone().for_each(|w| s.ensure(w as usize));
    let words: Vec<WordArray<'_>> = accumulation.filter_map(|w| s.array(w as usize)).collect();
    let arrays = wide::resolve(s, ds.colour_base as usize);
    let did = ds.ownership.is_some().then(|| s.array(DID_PLANE)).flatten();
    let (pitch, r, max) = (s.width() as usize, ds.clip, wide::MAX12 as f32);
    let mut fragments = 0;
    for y in r.y0..r.y1 {
        for x in r.x0..r.x1 {
            let index = y as usize * pitch + x as usize;
            // SAFETY: the pixel is inside the clip rectangle, inside the screen.
            if ds.ownership.as_ref().is_some_and(|o| !o.owns(ownership_plane(did.as_ref().map_or(0, |d| unsafe { d.load(index) })))) {
                continue;
            }
            // SAFETY: as above, for the words and the colour buffers.
            let get = |k: usize| words.get(k).map_or(1.0, |a| f32::from_bits(unsafe { a.load(index) }));
            let put = |k: usize, v: f32| {
                if let Some(a) = words.get(k) {
                    // SAFETY: as above.
                    unsafe { a.store(index, v.to_bits()) };
                }
            };
            let src = colour.map_or([0.0; 4], |b| unsafe { wide::load_in(&arrays, b, index) }.map(|c| c as f32 / max));
            for &(op, v) in passes {
                match op {
                    ACCUM | ACCUM_LOAD => (0..words.len().min(4)).for_each(|k| put(k, if op == ACCUM { get(k) } else { 0.0 } + v * src[k])),
                    ACCUM_MULT => (0..words.len()).for_each(|k| put(k, get(k) * v)),
                    ACCUM_ADD => (0..words.len()).for_each(|k| put(k, get(k) + v)),
                    _ => {
                        let out = [0, 1, 2, 3].map(|k| ((get(k) * v).clamp(0.0, 1.0) * max + 0.5) as u16);
                        for &b in &ds.colour[..ds.colours as usize] {
                            // SAFETY: as above; the draw's set-up allocated the words.
                            unsafe {
                                let old = wide::load_in(&arrays, b as usize, index);
                                wide::store_in(&arrays, b as usize, index, std::array::from_fn(|k| if ds.colour_mask[k] { out[k] } else { old[k] }));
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

/// Whether `op` runs under a draw state for a 12-bit window.
#[cfg(feature = "wgpu")]
fn wide_op(op: &StoreOp<'_>) -> bool {
    match op {
        StoreOp::Tri { ds, .. } | StoreOp::Clear { ds, .. } | StoreOp::Accumulate { ds, .. } | StoreOp::ClearAccumulation { ds, .. } | StoreOp::Frags { ds, .. } => ds.colour_wide,
        _ => false,
    }
}

/// Say the rows of `r` changed, for the CPU draws that mark their own damage.
fn mark(s: &PixelStore, r: Rect) {
    s.touch_rows(r.y0, r.y1);
}

fn plot(s: &PixelStore, word: usize, x: i64, y: i64, value: u32) {
    // Allocated whether or not the point lands: a draw's set-up allocates first.
    s.ensure(word);
    let a = s.array(word).expect("allocated by the set-up");
    let (w, h) = (s.width() as i64, s.height() as i64);
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    // SAFETY: the pixel is inside the managed area, which the array covers.
    unsafe { a.store(y as usize * a.pitch() + x as usize, value) };
    s.touch_rows(y as i32, y as i32 + 1);
}

fn fill_box(s: &PixelStore, word: usize, x1: i64, y1: i64, x2: i64, y2: i64, value: u32) {
    s.ensure(word);
    let a = s.array(word).expect("allocated by the set-up");
    let (xs, ys) = (crate::dev::kona::back::raster::lit(x1, x2), crate::dev::kona::back::raster::lit(y1, y2));
    let xs = xs.start.max(0)..xs.end.min(s.width() as i64);
    let ys = ys.start.max(0)..ys.end.min(s.height() as i64);
    let pitch = a.pitch();
    for y in ys.clone() {
        let row = y as usize * pitch;
        for x in xs.clone() {
            // SAFETY: both ranges are clipped to the managed area.
            unsafe { a.store(row + x as usize, value) };
        }
    }
    if xs.start < xs.end {
        s.touch_rows(ys.start as i32, ys.end as i32);
    }
}

#[allow(clippy::too_many_arguments, reason = "a bitmap is its place, its size, its bits and its colour")]
fn bitmap(s: &PixelStore, plane: usize, x0: i64, y0: i64, width: u32, height: u32, bits: &[u32], value: u32) {
    s.ensure(plane);
    let a = s.array(plane).expect("allocated by the set-up");
    let (w, h) = (s.width() as i64, s.height() as i64);
    let pitch = a.pitch();
    // The columns of the bitmap that land on the store.
    let (lo, hi) = ((-x0).max(0), (w - x0).min(width as i64));
    for r in 0..height as u64 {
        let y = y0 + r as i64;
        if y < 0 || y >= h || lo >= hi {
            continue;
        }
        let (row_bit, row_store) = (r * width as u64, y as usize * pitch);
        let (mut bit, end) = (row_bit + lo as u64, row_bit + hi as u64);
        while bit < end {
            let word = bits.get((bit / 32) as usize).copied().unwrap_or(0);
            if word == 0 {
                bit = (bit / 32 + 1) * 32;
                continue;
            }
            if word >> (31 - bit % 32) & 1 != 0 {
                // SAFETY: the column is inside `lo..hi`, clipped to the store.
                unsafe { a.store(row_store + (x0 + (bit - row_bit) as i64) as usize, value) };
            }
            bit += 1;
        }
    }
    if lo < hi {
        s.touch_rows(y0.clamp(0, h) as i32, (y0 + height as i64).clamp(0, h) as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev::kona::defs::pixel::ACCUM_RETURN;

    /// Accumulating a 12-bit buffer and returning it into the other buffer gives back what was
    /// drawn, with alpha in the fourth accumulation word and the source buffer untouched.
    #[test]
    fn a_12_bit_accumulation_returns_what_was_drawn() {
        let store = Store::new(4, 3);
        let s = store.cpu();
        (4..10).chain(20..24).for_each(|w| s.ensure(w));
        let c = [0xabc, 0x123, 0xfed, 0x456];
        let full = Rect { x0: 0, y0: 0, x1: 4, y1: 3 };
        // SAFETY: every index is inside the 4 x 3 arrays.
        (0..12).for_each(|i| unsafe { wide::store_at(s, 4, 0, i, c) });
        let ds = DrawState { clip: full, viewport: full, colour: [1, 0], colours: 1, colour_wide: true, colour_base: 4, ..DrawState::default() };
        let passes = [(ACCUM_LOAD, 1.0), (ACCUM_RETURN, 1.0)];
        let done = store.apply(StoreOp::Accumulate { ds: &ds, accumulation: 20..24, colour: Some(0), passes: &passes });
        assert_eq!(done.fragments, 12);
        for i in 0..12 {
            // SAFETY: as above.
            assert_eq!(unsafe { (wide::load_at(s, 4, 1, i), wide::load_at(s, 4, 0, i)) }, (c, c), "pixel {i}");
        }
        assert_eq!(s.read(1, 1, 23), (c[3] as f32 / wide::MAX12 as f32).to_bits());
    }
}
