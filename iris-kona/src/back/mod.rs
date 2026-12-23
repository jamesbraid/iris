//! The InfiniteReality pipe's drawing and display back end.
//!
//! `KonaBackend` takes the jobs the front end frames, keeps the pipe's
//! configuration (raster managers, texture memory per manager, managed area),
//! counts what it was sent and answers the `kona` monitor command. Behind it
//! are the commands that say what to draw, the tile scheduler, the pixel store
//! and the display.
//!
//! - `store`: the pixel store and the plane layout inside a pixel's words.
//! - `raster`: drawing into the store, the fill rule, and triangle set-up.
//! - `tiles`: the tile scheduler (slot ring, tile queues, workers, budget).
//! - `x`, `textport`, `gl`: the X server's integer path, the PROM's console and
//!   the GL client's commands; `context`: the state each rendering context keeps.
//! - `display`: the tables the scan-out reads and the frame's composition.
//! - `bench` (an ignored test): the fill rate of the integer drawing path.
//! - `census`, `replay` (tests only): the jobs a command stream sends the back
//!   end, and the replay of a recorded stream into a board.

#[cfg(test)]
mod bench;
pub mod display;
pub mod raster;
pub mod tiles;
pub mod snapshot;
pub mod store;
#[cfg(feature = "wgpu")]
pub mod gpu;
pub mod context;
pub mod draw;
pub mod gl;
pub mod textport;
pub mod x;
pub mod lodmath;
#[cfg(feature = "wgpu")]
pub mod gpu_lib;
#[cfg(test)]
mod golden;
#[cfg(test)]
pub mod census;
#[cfg(test)]
mod replay;
#[cfg(test)]
mod switch_tests;


use super::defs::*;
use super::ident::KonaConfig;
use super::handle::DisplayHandle;
use super::job::{BackPort, Grammar, Job, Reply};
use display::clock::{Clock, DisplayThread, FRAME_PERIOD};
use crate::gfx_display::GfxDisplay;
use display::screen::Display;
use display::tables::Tables;
use display::{ColourMap, Compositor};
use store::layout::{Budget, BufferConfig, Depth, Layout, Refusal};
use textport::Textport;
use context::Contexts;
use draw::RasterCounts;
use raster::Rect;
use tiles::Tiles;
use store::texture::{Exclusive, TextureStore, PAGE_WORDS};
use store::{Drained, Store, StoreOp};
use super::stream;
use crate::devlog::LogModule;
use std::io::{self, Write};
use std::sync::Arc;

/// The kinds of job the counters tell apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobKind {
    Textport,
    Kernel,
    Gl,
    Data,
    Bitmap,
    Video,
    Retrace,
    Context,
    Indirect,
    DmaIn,
    Dropped,
    FirmwareStart,
}

impl JobKind {
    const ALL: [JobKind; 12] = [
        JobKind::Textport,
        JobKind::Kernel,
        JobKind::Gl,
        JobKind::Data,
        JobKind::Bitmap,
        JobKind::Video,
        JobKind::Retrace,
        JobKind::Context,
        JobKind::Indirect,
        JobKind::DmaIn,
        JobKind::Dropped,
        JobKind::FirmwareStart,
    ];

    fn name(self) -> &'static str {
        match self {
            JobKind::Textport => "textport commands",
            JobKind::Kernel => "kernel commands",
            JobKind::Gl => "GL commands",
            JobKind::Data => "data runs",
            JobKind::Bitmap => "bitmaps",
            JobKind::Video => "video commands",
            JobKind::Retrace => "retrace tokens",
            JobKind::Context => "context changes",
            JobKind::Indirect => "indirect stores",
            JobKind::DmaIn => "DMA packets",
            JobKind::Dropped => "dropped words",
            JobKind::FirmwareStart => "firmware starts",
        }
    }

    fn of(job: &Job<'_>) -> JobKind {
        match job {
            Job::Command { grammar: Grammar::Textport, .. } => JobKind::Textport,
            Job::Command { grammar: Grammar::Kernel, .. } => JobKind::Kernel,
            Job::Command { grammar: Grammar::Gl, .. } => JobKind::Gl,
            Job::Data { .. } => JobKind::Data,
            Job::Bitmap { .. } => JobKind::Bitmap,
            Job::Video { .. } => JobKind::Video,
            Job::Retrace { .. } => JobKind::Retrace,
            Job::Context(_) => JobKind::Context,
            Job::Indirect { .. } => JobKind::Indirect,
            Job::DmaIn { .. } => JobKind::DmaIn,
            Job::Dropped { .. } => JobKind::Dropped,
            Job::FirmwareStart { .. } => JobKind::FirmwareStart,
        }
    }
}

/// Whether `selector` moves a region's pixels: a copy-down or a swap.
fn moves_pixels(selector: u32) -> bool {
    matches!(selector, PIPE_MEMORY_COPY_DOWN | PIPE_MEMORY_SWAP_IN | PIPE_MEMORY_SWAP_OUT)
}

/// The kernel's pipe-memory region commands the back end has seen, and the bytes
/// the swaps named. The front end frames them, answers them and moves the bytes
/// (a swap-out writes zeros of the region's size, a swap-in reads the buffer and
/// discards it); nothing in a pool lives in the back end yet, so it counts what
/// it was told. The texture and list steps give a swap-out the model's own
/// encoding of the region (the hardware's is unknown, and nothing the guest does
/// interprets the bytes between the two, inferred).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RegionCounts {
    placed: u64,
    copy_downs: u64,
    swapped_out: u64,
    swapped_in: u64,
    bytes_out: u64,
    bytes_in: u64,
}

impl RegionCounts {
    /// Count a kernel command if it is a region command. A swap's size is its
    /// size in granules times the granule times the copy count.
    fn note(&mut self, selector: u32, args: &[u32]) {
        let bytes = |a: &[u32]| a.get(2..5).map_or(0, |s| s.iter().map(|&w| w as u64).product());
        match selector {
            PIPE_MEMORY_RESERVE => self.placed += 1,
            PIPE_MEMORY_COPY_DOWN => self.copy_downs += 1,
            PIPE_MEMORY_SWAP_OUT => {
                self.swapped_out += 1;
                self.bytes_out += bytes(args);
            }
            PIPE_MEMORY_SWAP_IN => {
                self.swapped_in += 1;
                self.bytes_in += bytes(args);
            }
            _ => {}
        }
    }
}

/// A test double for the back end: it may answer a job (`Some` short-circuits
/// the real one), and it notes the lifecycle calls, which it takes in place of the
/// real back end's (its display thread is not started). Only tests install one.
#[cfg(test)]
pub(super) struct TestHook {
    pub job: Box<dyn FnMut(&mut BackPort<'_>, &Job<'_>) -> Option<Reply> + Send>,
    pub events: Arc<parking_lot::Mutex<Vec<&'static str>>>,
    pub on_attach: Option<Box<dyn FnMut(DisplayHandle) + Send>>,
}

/// A hook that answers every job as nothing, as a board with no drawing does:
/// retrace tokens set the tag, DMA rows are unclaimed.
#[cfg(test)]
pub(super) fn null_hook() -> TestHook {
    TestHook {
        job: Box::new(|port, job| {
            Some(match job {
                Job::Retrace { tag } => {
                    port.set_retrace_tag(*tag);
                    Reply::Done
                }
                Job::DmaIn { .. } => Reply::Unclaimed,
                _ => Reply::Done,
            })
        }),
        events: Arc::default(),
        on_attach: None,
    }
}

/// The InfiniteReality back end.
pub struct KonaBackend {
    cfg: KonaConfig,
    counts: [u64; JobKind::ALL.len()],
    resets: u64,
    /// Held between `attach` and `stop`, for the display thread once there is
    /// one.
    handle: Option<DisplayHandle>,
    /// What the display thread paces, and the thread while the board runs.
    clock: Arc<Clock>,
    thread: Option<DisplayThread>,
    /// The compositor a caller that supplies the frame boundaries itself drives (`attach_manual`), in
    /// place of the thread.
    manual: Option<Compositor>,
    /// Swaps wait here for the next `frame` instead of showing at once (`latch_swaps`).
    latch: bool,
    swaps: Vec<(u32, u8)>,
    /// The swap-ready line is held low by another pipe (`set_swap_ready_held`); not saved, the shell sets it.
    swap_held: bool,
    /// Per channel, moves when a video format load, disable, enable, reset, start or state load may have changed
    /// the channel's scan-out timing (`channel_timing`). Not saved.
    timing_generation: [u64; display::channels::CHANNELS],
    /// The window the board shows the guest, which the machine keeps a clone
    /// of (`KonaBackend::display`).
    display: Arc<Display>,
    /// The display's scan-out on the GPU, when the machine gave the board one.
    #[cfg(feature = "wgpu")]
    scanout: display::scanout::Shared,
    /// The textport's colour map, copied by the display once a frame.
    map: Arc<parking_lot::Mutex<ColourMap>>,
    /// The X server's colour map and display-ID table, which the display
    /// reads a frame at a time.
    tables: Arc<parking_lot::Mutex<Tables>>,
    store: Arc<Store>,
    textport: Textport,
    /// The X path's state, one copy per rendering context.
    contexts: Contexts,
    regions: RegionCounts,
    /// DAC cursor loads and refusals, as counts. The cursors themselves are in the display tables.
    dac_cursor_loads: u64,
    dac_cursor_refused: u64,
    /// The display generator's channels, which the video commands set.
    channels: display::channels::Channels,
    /// The display option board's side of the display requests, and the shell's device for it.
    option: display::option::OptionBoard,
    /// What the texture commands did.
    tex_counts: gl::texture::TexCounts,
    pix_counts: gl::pixels::Counts,
    query_counts: gl::query::Counts,
    /// Test hooks: a back end test double that may answer a job, and the census tap.
    #[cfg(test)]
    pub(super) hook: Option<TestHook>,
    #[cfg(test)]
    pub(super) tap: Option<(Arc<parking_lot::Mutex<census::Census>>, Arc<std::sync::atomic::AtomicUsize>)>,
    /// The GL half of the token layer: assembly scratch and counts, and where its vertices go.
    gl: gl::GlPath,
    /// What the GL path made in one job, until set-up takes it.
    prims: raster::Prims,
    /// The tile scheduler, made when the first raster job comes so a board that
    /// never draws GL has no worker threads, and what set-up counted.
    tiles: Option<Tiles>,
    raster: RasterCounts,
    /// Buffer-configuration commands that got a layout, and those refused by
    /// reason (indexed by `Refusal`).
    layouts: u64,
    refused: [u64; Refusal::ALL.len()],
    /// Buffer-configuration commands that were not ten words, and whether that
    /// has been logged.
    malformed: u64,
    malformed_logged: bool,
    /// The layout of the last buffer configuration that got one.
    last_layout: Option<Layout>,
    /// A layout `buffer_config` made, for the job to hand the current context:
    /// its level and whether the window is double buffered.
    pending_config: Option<(i32, bool, Layout, u32)>,
}

/// Where on the return page a video Get's reply goes.
const VIDEO_REPLY_OFFSET: u32 = 8;

/// Where on the return page a pixel read's bytes go: after the ready word and
/// the word the reader skips.
const PIXEL_REPLY_OFFSET: u32 = 8;

/// Write a finished read to its host buffer a line at a time, after checking
/// that every line has somewhere to go, so a read is written whole or not at
/// all. False if a line is unmapped or fails on the bus.
fn write_lines(port: &mut BackPort<'_>, done: &x::pixel::FeedDone) -> bool {
    let lines = || done.data.chunks(done.line).enumerate().map(|(i, line)| (done.io + i as u64 * done.pitch, line));
    lines().all(|(at, line)| port.device_mapped(at, line.len())) && lines().all(|(at, line)| port.device_write(at, line))
}

impl KonaBackend {
    /// A CPU back end, for tests. With the `wgpu` feature and `KONA_TEST_GPU_ARM` set it draws on
    /// the GPU instead (`KONA_TEST_GPU` picks the device), to run the suites that were written for
    /// the CPU arm against the other one.
    #[cfg(test)]
    pub fn new(cfg: KonaConfig) -> Self {
        #[cfg(feature = "wgpu")]
        if std::env::var_os("KONA_TEST_GPU_ARM").is_some() {
            if let Some(gpu) = gpu::tests::shared_gpu() {
                return Self::with_gpu(cfg, Some(gpu)).expect("a store on the test GPU");
            }
        }
        Self::on(cfg, Store::with_texture(cfg.managed.0, cfg.managed.1, TextureStore::with_capacity_bytes(cfg.texture_bytes_per_rm())))
    }

    /// A back end that draws on `gpu` when there is one (`[graphics] raster = "wgpu"`), else on
    /// the CPU. A GPU that cannot hold the screen is an error here, not a quiet CPU back end.
    pub fn with_gpu(cfg: KonaConfig, gpu: Option<crate::SharedGpu>) -> Result<Self, String> {
        cfg.check_managed()?;
        let tex = TextureStore::with_capacity_bytes(cfg.texture_bytes_per_rm());
        #[cfg(feature = "wgpu")]
        if let Some(gpu) = gpu {
            let mut back = Self::on(cfg, Store::with_gpu(gpu.clone(), cfg.managed.0, cfg.managed.1, tex)?);
            back.scan_out_on(gpu)?;
            return Ok(back);
        }
        #[cfg(not(feature = "wgpu"))]
        if let Some(never) = gpu {
            match never {}
        }
        Ok(Self::on(cfg, Store::with_texture(cfg.managed.0, cfg.managed.1, tex)))
    }

    /// Compose the display on `gpu` too: the frame is made there from the store's planes, and a
    /// window on the same device shows it without a readback. The managed area may be too big for
    /// the device's buffer limits, and then the CPU composes. A GPU that fails later stops the
    /// machine (it was given the device's fatal callback).
    #[cfg(feature = "wgpu")]
    fn scan_out_on(&mut self, gpu: crate::SharedGpu) -> Result<(), String> {
        let (w, h) = (self.store.cpu().width(), self.store.cpu().height());
        let Some(sc) = display::scanout::GpuScanout::new(&gpu, w, h)? else { return Ok(()) };
        eprintln!("kona: scan-out on the GPU: {}", gpu.caps);
        self.display.set_gpu(gpu);
        *self.scanout.lock() = Some(sc);
        Ok(())
    }

    fn on(cfg: KonaConfig, store: Store) -> Self {
        let map = Arc::new(parking_lot::Mutex::new(ColourMap::default()));
        let store = Arc::new(store);
        let tables = Arc::<parking_lot::Mutex<Tables>>::default();
        let display = Arc::new(Display::detached());
        display.set_tables(tables.clone());
        KonaBackend {
            store: store.clone(),
            textport: Textport::with_map(map.clone()),
            map,
            tables,
            display,
            #[cfg(feature = "wgpu")]
            scanout: Arc::default(),
            contexts: Contexts::default(),
            regions: RegionCounts::default(),
            dac_cursor_loads: 0,
            dac_cursor_refused: 0,
            channels: display::channels::Channels::new(cfg.rm_count).with_budget(Budget::of(cfg.product)).with_count(cfg.display_board().channels as usize).with_option_mask(cfg.option_mask()),
            option: display::option::OptionBoard::new(cfg.option_mask()),
            tex_counts: Default::default(),
            pix_counts: Default::default(),
            query_counts: Default::default(),
            #[cfg(test)]
            hook: None,
            #[cfg(test)]
            tap: None,
            gl: gl::GlPath::new(cfg.managed),
            prims: raster::Prims::default(),
            tiles: None,
            raster: RasterCounts::default(),
            cfg,
            counts: [0; JobKind::ALL.len()],
            resets: 0,
            handle: None,
            clock: Arc::default(),
            thread: None,
            manual: None,
            latch: false,
            swaps: Vec::new(),
            swap_held: false,
            timing_generation: [0; display::channels::CHANNELS],
            layouts: 0,
            refused: [0; Refusal::ALL.len()],
            malformed: 0,
            malformed_logged: false,
            last_layout: None,
            pending_config: None,
        }
    }

    /// The pixel depth the last accepted frame-buffer set-up chose.
    pub fn pixel_depth(&self) -> Option<Depth> {
        self.channels.depth
    }

    /// A buffer configuration: lay its planes out in a pixel's words, within
    /// the host's budget, or count why not. The token layer will keep the
    /// layout per context; until then the last one is shown by `kona status`.
    fn buffer_config(&mut self, args: &[u32], area: (u32, u32)) {
        let Ok(words) = <&[u32; BufferConfig::WORDS]>::try_from(args) else {
            self.malformed += 1;
            if !std::mem::replace(&mut self.malformed_logged, true) {
                crate::dlog!(crate::devlog::LogModule::Kona, "kona: buffer configuration of {} words, not {}; refused", args.len(), BufferConfig::WORDS);
            }
            return;
        };
        let config = BufferConfig::from_words(words);
        match Layout::new(&config, 0, self.cfg.record_words_at(area)) {
            Ok(l) => {
                self.layouts += 1;
                self.pending_config = Some((config.level, config.double_buffer, l.clone(), config.samples));
                self.last_layout = Some(l);
            }
            Err(why) => self.refused[why as usize] += 1,
        }
    }

    /// The window this board shows the guest, to hand to the machine so
    /// `get_display` can return it.
    pub fn display(&self) -> Arc<Display> {
        self.display.clone()
    }

    /// Parse the small state over throwaway objects, to see that it parses, changing nothing.
    pub fn check_small<S: stream::Stream>(s: &mut S) {
        Tables::default().visit(s);
        Textport::default().visit(s);
        Contexts::default().visit(s);
        display::channels::Channels::new(0).visit(s);
    }

    /// Tell the display whether channel 0, the frame it shows, is blanked: by its own blanking or by
    /// a temporary blank of every channel.
    fn sync_blank(&self) {
        self.tables.lock().set_blank(self.channels.blanked || self.channels.channel[0].blanked);
    }

    /// The small state the back end holds, as the stream module reads and writes it: the
    /// display tables, the textport and every context. Refused on save when a context is
    /// part way through a primitive or a pixel transfer. The counters, the tile scheduler and
    /// what a frame is composed from are not saved.
    pub fn visit_small<S: stream::Stream>(&mut self, s: &mut S) -> Result<(), String> {
        if !s.loading() && self.contexts.busy() {
            return Err("a context is in the middle of a primitive or a pixel transfer".into());
        }
        self.visit_tables(s, false)
    }

    /// `visit_small`, then the primitives and pixel transfers contexts have part way, which
    /// `visit_small` refuses to save.
    pub fn visit_small_open<S: stream::Stream>(&mut self, s: &mut S) -> Result<(), String> {
        self.visit_tables(s, true)?;
        self.contexts.visit_open(s);
        self.gl.visit_open(s);
        Ok(())
    }

    /// The swaps latched for the next frame (id, buffer), in order: what a state of version 3 adds, so
    /// a save between a swap and its retrace keeps the swap instead of refusing.
    pub fn visit_swaps<S: stream::Stream>(&mut self, s: &mut S) {
        let mut flat: Vec<u32> = self.swaps.iter().flat_map(|&(id, bank)| [id, bank as u32]).collect();
        s.vec_u32(&mut flat);
        if s.loading() {
            self.swaps = flat.chunks_exact(2).map(|c| (c[0], (c[1] & 1) as u8)).collect();
        }
    }

    /// No swap waits (a load of a state that carries none).
    pub fn clear_swaps(&mut self) {
        self.swaps.clear();
    }

    /// `visit_swaps` over a throwaway list, to read past it.
    pub fn check_swaps<S: stream::Stream>(s: &mut S) {
        s.vec_u32(&mut Vec::new());
    }

    /// `check_small` and `visit_small_open`'s share of it, over throwaway objects.
    pub fn check_small_open<S: stream::Stream>(s: &mut S) {
        let (mut tables, mut textport, mut contexts) = (Tables::default(), Textport::default(), Contexts::default());
        tables.visit(s);
        textport.visit(s);
        contexts.visit(s);
        display::channels::Channels::new(0).visit(s);
        contexts.visit_open(s);
        gl::GlPath::new((0, 0)).visit_open(s);
    }

    /// `swaps_ok`: a swap latched for the next frame is carried by the state (`visit_swaps`); without
    /// it a save refuses one.
    fn visit_tables<S: stream::Stream>(&mut self, s: &mut S, swaps_ok: bool) -> Result<(), String> {
        if !s.loading() {
            self.drain();
            if !swaps_ok && !self.swaps.is_empty() {
                return Err("a swap waits for its retrace".into());
            }
        }
        self.tables.lock().visit(s);
        self.textport.visit(s);
        self.contexts.visit(s);
        self.channels.visit(s);
        if s.loading() {
            self.timing_generation.iter_mut().for_each(|g| *g += 1);
        }
        self.sync_blank();
        if s.loading() {
            self.drain();
            self.last_layout = None;
            self.pending_config = None;
        }
        Ok(())
    }

    /// The bulk state as chunks (see `snapshot`), after every queued raster job has run.
    pub fn save_chunks(&mut self, cs: &crate::chunk_store::ChunkStore) -> std::io::Result<Vec<snapshot::KonaChunk>> {
        self.drain();
        snapshot::save(&self.store, &self.tables.lock(), cs)
    }

    /// Read and check the bulk state from chunks, changing nothing.
    pub fn prepare_chunks(&mut self, cs: &crate::chunk_store::ChunkStore, list: &[snapshot::KonaChunk]) -> Result<snapshot::Prepared, String> {
        self.drain();
        snapshot::prepare(&self.store, &self.tables.lock(), cs, list)
    }

    /// Put what `prepare_chunks` read into the store.
    pub fn apply_chunks(&mut self, p: snapshot::Prepared) -> Result<(), String> {
        self.drain();
        // SAFETY: the tiles are drained, and nothing draws until the restore returns.
        let drained = unsafe { Drained::assume() };
        let applied = snapshot::apply(&self.store, drained, &mut self.tables.lock(), p);
        self.store.cpu().touch();
        applied
    }

    /// Restore the bulk state from chunks.
    #[allow(dead_code, reason = "the snapshot restore half; only the tests and replays call it so far")]
    pub fn load_chunks(&mut self, cs: &crate::chunk_store::ChunkStore, list: &[snapshot::KonaChunk]) -> Result<(), String> {
        let p = self.prepare_chunks(cs, list)?;
        self.apply_chunks(p)
    }

    /// The layout of the bulk state `save_stream` sends, for a snapshot that streams it.
    pub fn bulk_layout(&mut self) -> snapshot::Layout {
        self.drain();
        snapshot::layout(&self.store, &self.tables.lock())
    }

    /// Send the bulk state's non-zero pieces to `put`, a piece at a time.
    pub fn save_stream(&mut self, put: &mut dyn FnMut(&str, u64, Vec<u8>) -> Result<(), String>) -> Result<(), String> {
        self.drain();
        snapshot::save_stream(&self.store, &self.tables.lock(), put)
    }

    /// A loader for a streamed snapshot of `layout`; `apply_chunks` takes what it finishes.
    pub fn bulk_loader(&self, layout: &snapshot::Layout) -> Result<snapshot::Loader, String> {
        snapshot::Loader::new(&self.store, &self.tables.lock(), layout)
    }

    pub fn finish_loader(&self, l: snapshot::Loader) -> Result<snapshot::Prepared, String> {
        l.finish(&self.store)
    }

    /// Wire the machine's status-bar inputs into the display.
    pub fn set_status(&self, status: Arc<crate::status::MachineStatus>) {
        // The same window, whether the machine took `display()` before or after.
        self.display.set_status(status);
    }

    /// A reader of the store that needs no access to the back end's state.
    pub(super) fn pixels(&self) -> display::Pixels {
        display::Pixels::new(self.store.clone(), self.map.clone(), self.tables.clone())
    }

    #[allow(dead_code, reason = "for the machine and monitor; nothing reads it yet")]
    pub fn config(&self) -> &KonaConfig {
        &self.cfg
    }

    fn status(&self, w: &mut dyn Write) -> io::Result<()> {
        let c = &self.cfg;
        writeln!(w, "product           {}", c.spec().label)?;
        writeln!(w, "raster managers   {}", c.rm_count)?;
        writeln!(w, "texture per RM    {} MiB", c.texture_bytes_per_rm() >> 20)?;
        writeln!(w, "managed area      {} x {}", c.managed.0, c.managed.1)?;
        writeln!(w, "record bound      {} words per pixel", c.record_words())?;
        writeln!(w, "display handle    {}", if self.handle.is_some() { "attached" } else { "detached" })?;
        writeln!(w, "display           {} frames, thread {}", self.clock.frames(), if self.thread.is_some() { "running" } else { "stopped" })?;
        writeln!(w, "pixel store       {} word arrays of {} x {}", self.store.cpu().allocated().len(), self.store.cpu().width(), self.store.cpu().height())?;
        if let Some(line) = self.store.gpu_report() {
            writeln!(w, "pixel planes      on the GPU: {line}")?;
        }
        writeln!(w, "textport          colour {} raster {:?}, {} drawn, {} unmodelled", self.textport.colour(), self.textport.raster(), self.textport.drawn, self.textport.unmodelled)?;
        let x = &self.contexts.current().x;
        let gc = match x.gc() {
            Ok(g) => format!("{:?} fg {:#x} bg {:#x} mask {:#x} gx {}", g.target, g.foreground, g.background, g.mask, g.gx),
            Err(why) => format!("not decoded ({why:?})"),
        };
        writeln!(w, "X contexts        {} loaded; the last job's:", self.contexts.held())?;
        writeln!(w, "X gc              {gc}")?;
        writeln!(
            w,
            "X state           origin {:?}, {} clip rects ({} refused), scissor {:?}, {} runs dropped",
            x.origin(),
            x.clip_rects().len(),
            x.clips_refused,
            x.scissor(),
            x.runs_dropped
        )?;
        writeln!(w, "X stipple         {}", if x.stipple.is_loaded() { "loaded" } else { "none loaded" })?;
        let f = &x.fills;
        writeln!(w, "X fills           {} drawn, refused: {} context, {} target, {} destination", f.drawn, f.bad_context, f.other_target, f.bad_destination)?;
        let p = x.pixel_counts();
        writeln!(
            w,
            "X pixels          {} setups, {} writes ({} by DMA), {} copies, {} reads, {} finishes",
            p.setups, p.writes, p.dma_writes, p.copies, p.reads, p.finishes
        )?;
        writeln!(
            w,
            "  refused         {} context, {} target, {} destination, {} window copies, {} reads answered with zeros ({} frame-buffer word)",
            p.bad_context, p.other_target, p.bad_destination, p.window_copies, p.reads_refused, p.fb_word_reads
        )?;
        writeln!(w, "  rows            {} short or left owing, {} with no write waiting", p.short, p.unexpected)?;
        writeln!(w, "  read brackets   {} refused, {} with no completion posted (host buffer unwritable or no reason page)", p.bracket_refused, p.bracket_unposted)?;
        let r = &self.regions;
        writeln!(
            w,
            "memory regions    {} placed, {} copied down, {} swapped out ({} bytes), {} swapped in ({} bytes)",
            r.placed, r.copy_downs, r.swapped_out, r.bytes_out, r.swapped_in, r.bytes_in
        )?;
        writeln!(w, "display tables    {}", self.tables.lock().describe())?;
        let on: Vec<usize> = (0..self.channels.count()).filter(|&c| self.channels.channel[c].enabled).collect();
        let blanked: Vec<usize> = (0..self.channels.count()).filter(|&c| self.channels.channel[c].blanked).collect();
        writeln!(w, "video channels   enabled {:?}, blanked {:?} (channel 0's, and all while temporarily blanked, are drawn black), frame {} x {}{}", on, blanked, self.channels.frame.0, self.channels.frame.1, if self.channels.blanked { ", all blanked" } else { "" })?;
        let tables = self.tables.lock();
        let dac = tables.dac();
        writeln!(w, "DAC cursor        {} loads, {} refused; held for channels {:?}; channel 0's is {}", self.dac_cursor_loads, self.dac_cursor_refused, dac.cursors().map(|c| c.channel).collect::<Vec<_>>(), if tables.snapshot().has_dac_cursor() { "drawn" } else { "not drawn" })?;
        writeln!(w, "  the kernel's control value for the owning channel: {}", crate::defs::dac_cursor_control::describe(crate::defs::dac_cursor_control::KERNEL_OWNER))?;
        for c in dac.cursors() {
            writeln!(w, "  {}", c.describe())?;
        }
        drop(tables);
        let c = &self.tex_counts;
        let t = self.store.cpu().texture();
        writeln!(
            w,
            "textures          {} level loads ({} by DMA, {} refused, {} past memory), {} finishes, {} binds ({} refused), {} tokens not modelled; {} volume slice loads, {} volume binds; texture memory {} KiB held (peak {} KiB, ceiling {} KiB)",
            c.loads, c.dma_loads, c.unsupported_load, c.full, c.finishes, c.binds, c.bind_refused, c.unmodelled, c.volume_loads, c.volume_binds, t.resident_pages() * (PAGE_WORDS / 256), t.peak_pages() * (PAGE_WORDS / 256), t.cap_pages() * (PAGE_WORDS / 256)
        )?;
        writeln!(w, "detail            {} binds, {} filter tables; mode-1 base binds: {} forced linear (no matching detail bind), {} with a detail image found, {} without", c.detail_binds, c.filter_tables, c.detail_mismatched, c.detail_resolved, c.detail_unresolved)?;
        let g = &self.gl.counts;
        let t = self.tiles.as_ref().map(|t| t.stats()).unwrap_or_default();
        writeln!(
            w,
            "GL path           {} commands, {} vertices in {} primitives, {} draws handed over; {} clipped ({} away), {} culled, {} with no window position, {} errors",
            g.commands, g.vertices, g.primitives, self.raster.draws, g.clipped, g.clipped_away, g.culled, g.no_window_position, g.errors
        )?;
        let r = &self.raster;
        writeln!(
            w,
            "raster stage      {} triangles ({} with no area, {} with no sample, {} off the target), {} clears; {} points and {} lines handed over as triangles ({} of no length); {} workers, {}-pixel tiles; {} drains, {} with work queued{}",
            r.triangles, r.no_area, r.no_sample, r.off_target, r.clears, g.points, g.lines, g.empty_lines, self.cfg.threads, self.cfg.tile, t.drains, t.busy_drains, if self.is_poisoned() { ", POISONED" } else { "" }
        )?;
        if let Some(t) = &self.tiles {
            let s = t.stats();
            writeln!(w, "  scheduler       {} jobs, {} tile runs, at most {} pixels in flight, producer waited {} times", s.submitted, s.tile_runs, s.peak_cost, s.waits)?;
        }
        if !g.unmodelled.is_empty() || !g.caps.is_empty() {
            let list: Vec<String> = g.unmodelled.iter().map(|(s, n)| format!("{s:#x} x {n}")).chain(g.caps.iter().map(|(c, n)| format!("enable/disable of {c:#x} x {n}"))).collect();
            writeln!(w, "  not taken       {}", list.join(", "))?;
        }
        writeln!(w, "layouts           {} made", self.layouts)?;
        if self.malformed != 0 {
            writeln!(w, "  refused         {} x not {} words", self.malformed, BufferConfig::WORDS)?;
        }
        for r in Refusal::ALL {
            let n = self.refused[r as usize];
            if n != 0 {
                writeln!(w, "  refused         {n} x {r:?}")?;
            }
        }
        if let Some(l) = &self.last_layout {
            writeln!(w, "  last            colour {:?} depth {:?} stencil {:?} multisample {:?} accumulation {:?} ({} words)", l.colour, l.depth, l.stencil, l.multisample, l.accumulation, l.words())?;
        }
        writeln!(w, "resets            {}", self.resets)
    }

    /// What the GL path counted: the census of vertices, assembly, the
    /// texture-coordinate forms and what it did not take.
    fn gl_census(&self, w: &mut dyn Write) -> io::Result<()> {
        let g = &self.gl.counts;
        writeln!(w, "commands          {}", g.commands)?;
        writeln!(w, "begins by mode    {:?} (points, lines, loop, strip, triangles, tri strip, fan, quads, quad strip, polygon)", g.begins)?;
        writeln!(w, "rectangle begins  {} (drawn as quads)", g.rectangles)?;
        writeln!(w, "vertices          {} in {} primitives; {} outside a begin", g.vertices, g.primitives, g.stray)?;
        #[cfg(test)]
        writeln!(w, "vertex census     {} inside the window, {} outside it, {} outside the volume, {} behind the eye", g.inside, g.outside_window, g.outside_volume, g.behind)?;
        writeln!(w, "texcoord forms    1f {}, 2f {}, 2s {}, 3f {}, 4f {}", g.texcoord[0], g.texcoord[1], g.texcoord[2], g.texcoord[3], g.texcoord[4])?;
        writeln!(w, "clipping          {} clipped ({} away), {} culled, {} with no window position", g.clipped, g.clipped_away, g.culled, g.no_window_position)?;
        writeln!(w, "handed over       {} draws, {} triangles", self.raster.draws, self.raster.triangles)?;
        let r = &self.raster;
        writeln!(w, "raster stage      {} triangles ({} no area, {} no sample, {} off the target), {} clears; {} points and {} lines", r.triangles, r.no_area, r.no_sample, r.off_target, r.clears, g.points, g.lines)?;
        writeln!(w, "multisample       {} draws ({} with alpha to mask, {} with a sample mask), by the model's own rules", r.multisampled, r.alpha_to_mask, r.sample_mask)?;
        let c = &self.tex_counts;
        writeln!(w, "textures          {} level loads ({} by DMA, {} detail image loads, {} volume slice loads, {} refused, {} past memory), {} finishes, {} binds ({} of volumes, {} refused), {} tokens not modelled", c.loads, c.dma_loads, c.detail_loads, c.volume_loads, c.unsupported_load, c.full, c.finishes, c.binds, c.volume_binds, c.bind_refused, c.unmodelled)?;
        let t = self.store.cpu().texture();
        writeln!(w, "texture memory   {} KiB held in {} pages, peak {} KiB, ceiling {} KiB", t.resident_pages() * (PAGE_WORDS / 256), t.resident_pages(), t.peak_pages() * (PAGE_WORDS / 256), t.cap_pages() * (PAGE_WORDS / 256))?;
        writeln!(w, "texel read-backs  {} ({} in a bracket); answered with zeros: {} for a format or type the packer does not know, {} for a level not loaded; {} too big; {} with nowhere to answer", c.reads, c.reads_bracketed, c.read_unsupported, c.read_missing, c.read_oversize, c.read_unposted)?;
        if let Some(l) = &self.last_layout {
            writeln!(w, "last layout       colour {:?} depth {:?} stencil {:?} multisample {:?} accumulation {:?}", l.colour, l.depth, l.stencil, l.multisample, l.accumulation)?;
        }
        writeln!(w, "pixel operations  {}", self.pix_counts.render())?;
        writeln!(w, "queries           {}", self.query_counts.render())?;
        for (s, n) in &g.unmodelled {
            writeln!(w, "not taken         {s:#x} x {n}")?;
        }
        for (c, n) in &g.caps {
            writeln!(w, "capability        {c:#x} (enable or disable) not read x {n}")?;
        }
        Ok(())
    }

    fn counters(&self, w: &mut dyn Write) -> io::Result<()> {
        for k in JobKind::ALL {
            writeln!(w, "{:18}{}", k.name(), self.counts[k as usize])?;
        }
        Ok(())
    }
}

/// What the front end calls on the back end: a job, and the board's lifecycle.
impl KonaBackend {
    pub fn job(&mut self, port: &mut BackPort<'_>, job: Job<'_>) -> Reply {
        #[cfg(test)]
        {
            if let Some((census, at)) = &self.tap {
                census.lock().tally(&job, at.load(std::sync::atomic::Ordering::Relaxed));
            }
            if let Some(hook) = &mut self.hook {
                if let Some(reply) = (hook.job)(port, &job) {
                    return reply;
                }
            }
        }
        // A retrace changes no pixel; every other job may. The flag goes up after
        // the job's own writes (the tiles and store ops raise it for theirs), so a frame the
        // display started meanwhile is followed by another.
        let retrace = matches!(job, Job::Retrace { .. });
        // A draw through the tiles or a store op marks the rows it writes itself.
        let marks_rows = !self.store.is_gpu() && self.marks_its_rows(port, &job);
        let reply = self.handle_job(port, job);
        if !retrace && !marks_rows {
            self.store.cpu().touch();
        }
        reply
    }

    /// Whether `job` writes pixels by tile jobs and store ops alone, which mark their rows, and leaves what the
    /// picture is shown through alone. A clear of the unshown accumulation planes is left out to be safe.
    fn marks_its_rows(&mut self, port: &BackPort<'_>, job: &Job<'_>) -> bool {
        match job {
            Job::Command { grammar: Grammar::Gl, selector, args, .. } => gl::class(*selector) == gl::Class::Geometry && !(*selector == CLEAR_SELECTED_BUFFERS && args.first().is_some_and(|m| m & crate::defs::gl::ACCUM_BUFFER_BIT != 0)),
            Job::Command { grammar: Grammar::Textport, selector, .. } => matches!(*selector, TEXTPORT_SET_COLOUR | TEXTPORT_SET_RASTER_POSITION | TEXTPORT_FILL_BOX | TEXTPORT_PLOT_POINT | TEXTPORT_UNMODELLED_1 | TEXTPORT_UNMODELLED_7 | TEXTPORT_UNMODELLED_8),
            Job::Command { grammar: Grammar::Kernel, selector, .. } => x::state::is_load(*selector) || x::fill::paints(*selector) || x::fill::is_draw(*selector) || x::pixel::is_pixel(*selector),
            Job::Data { grammar: Grammar::Kernel, selector, .. } => matches!(*selector, x::pixel::X_PIXEL_WRITE | x::stipple::X_STORE_STIPPLE),
            Job::Bitmap { .. } => true,
            // A DMA packet is an X image's rows when nothing else waits for it.
            Job::DmaIn { .. } => {
                let c = self.contexts.select(port.context());
                c.tex.pending.is_none() && c.gl.pix.pending.is_none() && c.x.dma_write_words().is_some()
            }
            _ => false,
        }
    }

    /// The board is starting: spawn the display thread, which raises the video
    /// interrupt through `handle`.
    pub fn attach(&mut self, handle: DisplayHandle) {
        #[cfg(test)]
        if let Some(hook) = &mut self.hook {
            hook.events.lock().push("attach");
            if let Some(f) = &mut hook.on_attach {
                f(handle);
            }
            return;
        }
        let sink = Compositor::new(self.store.clone(), textport::COLOUR_WORD, self.map.clone(), self.tables.clone(), self.display.clone());
        #[cfg(feature = "wgpu")]
        let sink = sink.with_scanout(self.scanout.clone());
        self.thread = Some(DisplayThread::spawn(self.clock.clone(), handle.clone(), FRAME_PERIOD, sink));
        self.handle = Some(handle);
    }

    /// The display clock `frame` raises the video interrupt through.
    pub fn clock(&self) -> Arc<Clock> {
        self.clock.clone()
    }

    /// As `attach`, with no display thread: `frame` is the caller's, at each frame boundary it chooses.
    pub fn attach_manual(&mut self, handle: DisplayHandle) {
        let sink = Compositor::new(self.store.clone(), textport::COLOUR_WORD, self.map.clone(), self.tables.clone(), self.display.clone());
        #[cfg(feature = "wgpu")]
        let sink = sink.with_scanout(self.scanout.clone());
        self.manual = Some(sink);
        self.handle = Some(handle);
    }

    /// Compose the frame on the GPU scan-out now and hand back its buffer, with no readback: the
    /// words are 0xAABBGGRR, rows from the top, valid until the next compose. None when this back
    /// end has no GPU scan-out (a CPU store, or planes too big for the device).
    #[cfg(feature = "wgpu")]
    pub fn lend_frame(&mut self) -> Result<Option<(wgpu::Buffer, u32, u32)>, String> {
        let shared = self.scanout.clone();
        let mut guard = shared.lock();
        let Some(sc) = guard.as_mut() else { return Ok(None) };
        self.drain();
        let map = self.map.lock().clone();
        let tables = self.tables.lock().snapshot();
        sc.compose(&self.store, textport::COLOUR_WORD, &map, &tables).inspect_err(|e| sc.fail(e))?;
        Ok(Some((sc.output().clone(), self.store.cpu().width(), self.store.cpu().height())))
    }

    /// As `lend_frame`, composed into `dst` as 0x00RRGGBB words of `stride_words` a row; the size.
    #[cfg(feature = "wgpu")]
    pub fn compose_into(&mut self, dst: &dyn std::any::Any, stride_words: u32) -> Result<Option<(u32, u32)>, String> {
        let shared = self.scanout.clone();
        let mut guard = shared.lock();
        let Some(sc) = guard.as_mut() else { return Ok(None) };
        let dst = match (dst.downcast_ref::<wgpu::Buffer>(), dst.downcast_ref::<std::sync::Arc<wgpu::Buffer>>()) {
            (Some(b), _) => b,
            (None, Some(b)) => b.as_ref(),
            (None, None) => return Err("compose_into: the destination is not a wgpu buffer".into()),
        };
        // A destination that cannot hold the frame is refused before the device is touched.
        iris_display::wgpu::Scanout::check_into(self.store.cpu().width() as u32, self.store.cpu().height() as u32, dst, stride_words)?;
        self.drain();
        let map = self.map.lock().clone();
        let tables = self.tables.lock().snapshot();
        sc.compose_into(&self.store, textport::COLOUR_WORD, &map, &tables, dst, stride_words).inspect_err(|e| sc.fail(e)).map(Some)
    }

    /// Hold each swap until the next `frame`, as a pipe that changes the displayed buffer at a
    /// retrace does, instead of showing it when the command is reached.
    pub fn latch_swaps(&mut self, on: bool) {
        self.latch = on;
    }

    /// Whether channel `index` is blanked: by its own blanking, or by the temporary blank of every channel.
    pub fn channel_blanked(&self, index: usize) -> bool {
        self.channels.blanked || self.channels.channel.get(index).is_some_and(|c| c.blanked)
    }

    /// The channels that run, each a head of the pipe: the display channels in order, then the option board's.
    pub fn running_channels(&self) -> Vec<usize> {
        let option = self.channels.option_index();
        (0..self.channels.count()).chain(option).filter(|&c| self.channels.channel[c].enabled).collect()
    }

    /// The scan-out timing of channel `index`: the format-load timing (`Channel::head_timing`) of the channel it
    /// shows (`Channels::shown`: its own, or its source's while it runs dependent), as
    /// (clock Hz, frame clocks, fields, lines, generation).
    pub fn channel_timing(&self, index: usize) -> Option<(u32, u64, u32, u32, u64)> {
        let own = self.channels.channel.get(index)?;
        let shown = &self.channels.channel[self.channels.shown(index)];
        let (hz, frame_clocks, fields, lines) = shown.head_timing().filter(|_| own.enabled)?;
        Some((hz, frame_clocks, fields, lines, self.timing_generation[index]))
    }

    /// The DAC cursor of the current frame drawn over `out`, ten-bit pixels (`0x00` then red, green,
    /// blue, ten bits each) in rows of `stride`: the one place the model's colours are wider than eight bits.
    pub fn draw_dac_cursor_wide(&self, out: &mut [u32], stride: usize, w: usize, h: usize) {
        self.tables.lock().snapshot().draw_dac_cursor_wide(out, stride, w, h);
    }

    /// The shell's device for the display option board, or none: it answers the display-bus accesses the
    /// firmware makes for the board. It stays through a reset and a load.
    pub fn set_display_bus(&mut self, slave: Option<Box<dyn display::option::DisplayBusSlave>>) {
        self.option.set_slave(slave);
    }

    /// The display-bus words saved from version 7 of the engine's state.
    pub fn visit_sync<S: stream::Stream>(&mut self, s: &mut S) {
        let mut words = self.option.saved_words();
        s.vec_u32(&mut words);
        if s.loading() {
            self.option.restore_words(&words);
        }
    }

    /// The TVO's phase, blank and monitor state, saved from version 9 of the engine's state.
    pub fn visit_tvo<S: stream::Stream>(&mut self, s: &mut S) {
        let mut words = self.option.saved_tvo();
        s.vec_u32(&mut words);
        if s.loading() {
            self.option.restore_tvo(&words);
        }
    }

    /// A state that carries none: the power-on TVO state.
    pub fn clear_tvo(&mut self) {
        self.option.restore_tvo(&[]);
    }

    /// `visit_tvo` over a throwaway, to read past it.
    pub fn check_tvo<S: stream::Stream>(s: &mut S) {
        s.vec_u32(&mut Vec::new());
    }

    /// A state that carries none: nothing written yet.
    pub fn clear_sync(&mut self) {
        self.option.restore_words(&[]);
    }

    /// `visit_sync` over a throwaway, to read past it.
    pub fn check_sync<S: stream::Stream>(s: &mut S) {
        s.vec_u32(&mut Vec::new());
    }

    /// Whether the shared swap-ready line is held low by another pipe: the VOC copy from next to now (the swaps)
    /// waits at the frame boundary while it is. Released, the waiting swaps show at the next frame. The shell
    /// combines the pipes' drives (`Event::SwapReady`); the polarity and timing of the real line are unknown, so
    /// "held" is an approximation of a pipe waiting for the others.
    pub fn set_swap_ready_held(&mut self, held: bool) {
        self.swap_held = held;
    }

    /// The option board's control register (0xc006) as its device holds it (`OptionBoard::control`).
    pub fn option_control(&mut self) -> Option<u32> {
        self.option.control()
    }

    /// Whether the option board's channel exists (the firmware's probe found its chips), and its index.
    pub fn option_channel(&self) -> Option<usize> {
        self.channels.option_index()
    }

    /// Channel 0's DAC cursor: its origin in screen pixels from the top left, and whether it is enabled (`Dac::state`).
    pub fn dac_cursor(&self) -> (i32, i32, bool) {
        self.tables.lock().dac().state()
    }

    /// Where the pointer is on channel 0: the glyph cursor's box origin, else the DAC's (`Tables::cursor_origin`).
    pub fn cursor_origin(&self) -> Option<(i32, i32)> {
        self.tables.lock().cursor_origin()
    }

    /// The channel a request's channel word names (`Channels::physical`).
    pub fn channel_index(&self, word: u32) -> Option<usize> {
        self.channels.physical(word)
    }

    /// The state the option board keeps beside the channels, saved from version 5 of the engine's state.
    pub fn visit_option<S: stream::Stream>(&mut self, s: &mut S) {
        let mut present = self.option.present();
        s.bool(&mut present);
        if s.loading() {
            self.option.restore(present);
            self.channels.set_option_channel(present);
        }
    }

    /// A state that carries no option board state: nothing probed.
    pub fn restore_option(&mut self, present: bool) {
        self.option.restore(present);
        self.channels.set_option_channel(present);
    }

    /// `visit_option` over a throwaway, to read past it.
    pub fn check_option<S: stream::Stream>(s: &mut S) {
        s.bool(&mut false);
    }

    /// The input rectangle of the managed area that channel `index` shows, as (x, top row from the top, width, height)
    /// clipped to the `managed` area, the window a channel's output shows: its own, or its source's while it runs
    /// dependent (`Channels::shown`); None when the channel does not exist or is not running.
    pub fn channel_window(&self, index: usize, managed: (u32, u32)) -> Option<(u32, u32, u32, u32)> {
        let own = self.channels.channel.get(index)?;
        let live = index < self.channels.count() || self.channels.option_index() == Some(index);
        let c = &self.channels.channel[self.channels.shown(index)];
        let (w, h) = managed;
        if !live || !own.enabled || c.input[2] == 0 || c.input[3] == 0 {
            return None;
        }
        let [x, top_from_bottom, cw, ch] = c.input;
        let y = h.checked_sub(1)?.saturating_sub(top_from_bottom);
        let (cw, ch) = (cw.min(w.saturating_sub(x)), ch.min(h - y));
        (cw != 0 && ch != 0).then_some((x, y, cw, ch))
    }

    /// Whether a swap waits for a frame.
    pub fn swaps_waiting(&self) -> bool {
        !self.swaps.is_empty()
    }

    fn show_bank(&mut self, id: u32, bank: u8) {
        self.tables.lock().load_bank(id, bank);
        self.contexts.swapped(id, bank);
    }

    /// The buffer display id `id` shows once the swaps issued so far have taken effect: what a
    /// draw or a window placed now must treat as the front buffer.
    fn drawn_bank(&self, id: u32) -> u8 {
        self.swaps.iter().rev().find(|s| s.0 == id).map_or_else(|| self.tables.lock().bank(id), |s| s.1)
    }

    /// A frame boundary of a back end attached with `attach_manual`: the waiting swaps show, the
    /// video interrupt rises, and the frame is composed.
    pub fn frame(&mut self) {
        if !self.swap_held {
            for (id, bank) in std::mem::take(&mut self.swaps) {
                self.tables.lock().load_bank(id, bank);
                self.store.cpu().touch();
            }
        }
        // No refresh thread composes a manual back end's frame: the caller takes it (`lend_frame`).
        if let (Some(h), Some(_)) = (&self.handle, &self.manual) {
            self.clock.frame(h);
        }
    }

    pub fn reset(&mut self) {
        #[cfg(test)]
        if let Some(hook) = &self.hook {
            hook.events.lock().push("reset");
            return;
        }
        self.resets += 1;
        self.swaps.clear();
        // Jobs queued before the reset finish first: they write the store it clears.
        self.drain();
        if let Some(t) = &mut self.tiles {
            t.clear_poison();
        }
        // SAFETY: the tiles are drained, and nothing draws until the reset returns.
        self.store.apply(StoreOp::Reset(unsafe { Drained::assume() }));
        self.textport.reset();
        self.tables.lock().reset();
        self.contexts.reset();
        self.regions = RegionCounts::default();
        self.dac_cursor_loads = 0;
        self.dac_cursor_refused = 0;
        self.channels.reset();
        self.option.reset();
        self.timing_generation.iter_mut().for_each(|g| *g += 1);
        self.sync_blank();
        self.tex_counts = Default::default();
        self.pix_counts = Default::default();
        self.query_counts = Default::default();
        #[cfg(test)]
        let census = self.gl.census;
        self.gl = gl::GlPath::new(self.cfg.managed);
        #[cfg(test)]
        {
            self.gl.census = census;
        }
        self.raster = Default::default();
        self.last_layout = None;
        self.pending_config = None;
    }

    pub fn stop(&mut self) {
        #[cfg(test)]
        if let Some(hook) = &self.hook {
            hook.events.lock().push("stop");
            return;
        }
        // The tile workers run what is queued, then join; the display thread joins after.
        self.tiles = None;
        // As VPro's stop does: a stop from the main thread must leave the
        // renderer to the main thread (the macOS hang `DisplayStop` exists for),
        // so the request is made before the display thread, which releases the
        // renderer as its last act, is joined.
        self.display.display_stop().request();
        // The display thread joins first: it may be inside a handle call.
        self.thread = None;
        self.manual = None;
        self.handle = None;
    }

    pub fn quiesce(&mut self) {
        #[cfg(test)]
        if let Some(hook) = &self.hook {
            hook.events.lock().push("quiesce");
            return;
        }
        self.drain();
        self.clock.quiesce(self.thread.is_some());
    }

    pub fn resume(&mut self) {
        #[cfg(test)]
        if let Some(hook) = &self.hook {
            hook.events.lock().push("resume");
            return;
        }
        self.clock.resume();
    }

    pub fn monitor(&mut self, args: &[&str], w: &mut dyn Write) -> io::Result<bool> {
        match args {
            ["status"] => self.status(w)?,
            ["counters"] => self.counters(w)?,
            _ if self.pixels().read(args, w)? => {}
            ["gl"] => self.gl_census(w)?,
            #[cfg(test)]
            ["gl", "census"] => {
                self.gl.census = true;
                writeln!(w, "kona: GL census on: every vertex is also measured against the window")?;
            }
            ["gl", "clear"] => {
                self.gl.counts = Default::default();
                self.raster = Default::default();
            }
            ["help"] | [] => writeln!(w, "kona: status|counters|hash|pix X Y|shot FILE.png|gl [clear]")?,
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// Whether `job` reads or writes the pixel store without taking a surface, and
/// so has to wait for the queued raster jobs itself: a swap, a retrace, a GL
/// finish and the region moves. Anything that draws or reads pixels gets its
/// `Surface` from `raster::surface`, which waits.
fn drains_first(job: &Job<'_>) -> bool {
    match job {
        Job::Command { grammar: Grammar::Gl, selector, .. } => *selector == FINISH_DRAIN_PIPE_AND_SIGNAL_COMPLETION,
        Job::Retrace { .. } => true,
        Job::Command { grammar: Grammar::Kernel, selector, args, .. } => {
            moves_pixels(*selector)
                // A swap, the display-mode token with a window.
                || (*selector == DISPLAY_MODE_BYTE && args.first().is_some_and(|&window| window != 0))
        }
        _ => false,
    }
}

/// Exclusive use of the texture store, taken after the tile workers have finished. The workers read
/// the planes without a lock, so a write may happen only while none runs; every writer in the
/// back end gets its `Exclusive` here, which waits for them first, so a write that skips the wait
/// cannot be written down. Nothing draws until the caller returns: the producer is this thread.
fn texture_exclusive<'a>(tiles: &mut Option<Tiles>, store: &'a Store) -> Exclusive<'a> {
    if let Some(t) = tiles {
        let _ = t.drain();
    }
    // SAFETY: the tiles are drained, and the producer submits nothing until the caller is done.
    unsafe { store.cpu().texture().exclusive() }
}

/// Slots in the job ring, and the budget in pixels of work in flight.
const RING: usize = 1 << 10;
const BUDGET: u64 = 1 << 17;
/// The tile size used when `[graphics] tile` is not a power of two.
const DEFAULT_TILE: u32 = 32;

/// A tile scheduler for `store`.
fn make_tiles(store: &Arc<Store>, cfg: &KonaConfig, handle: &Option<DisplayHandle>) -> Tiles {
    // A tile size that is not a power of two is a configuration mistake: say so and use the default.
    Tiles::new(store.clone(), cfg.tile, cfg.threads, RING, BUDGET, activity(handle)).unwrap_or_else(|why| {
        crate::dlog!(crate::devlog::LogModule::Kona, "kona: tile size {} refused ({why:?}); using {DEFAULT_TILE}", cfg.tile);
        Tiles::new(store.clone(), DEFAULT_TILE, cfg.threads, RING, BUDGET, activity(handle)).expect("the default tile size is a power of two")
    })
}

impl KonaBackend {
    /// The tile scheduler, made now if it is not yet.
    fn tiles(&mut self) -> &mut Tiles {
        let (store, cfg, handle) = (&self.store, &self.cfg, &self.handle);
        self.tiles.get_or_insert_with(|| make_tiles(store, cfg, handle))
    }

    /// Everything drawn so far is finished and current in the CPU mirror: the raster jobs have run, the GPU's open batch is
    /// submitted and the GPU done with it, and every allocated plane is read back. For a completion fence.
    pub fn sync_all(&mut self) -> Result<(), String> {
        self.drain();
        self.store.sync_gpu()?;
        self.store.observe_all();
        Ok(())
    }

    /// Wall time the tile pool's workers have spent drawing, summed over them; 0 with no workers.
    pub fn busy_ns(&self) -> u64 {
        self.tiles.as_ref().map_or(0, |t| t.stats().busy_ns)
    }

    /// What the GPU store has done: records, batches, copies, readbacks, copies refused for a word too wide, and the ops
    /// that ran on the CPU for want of a GPU kernel (a run that must prove the GPU did the work wants that at 0). None on
    /// the CPU arm.
    #[cfg(feature = "wgpu")]
    pub fn gpu_counters(&mut self) -> Option<[u64; 6]> {
        self.drain();
        let (s, refused) = self.store.gpu_stats()?;
        Some([s.records, s.flushes, s.copies, s.readbacks, refused, s.cpu_ops])
    }

    /// Wait until every raster job has run.
    pub fn drain(&mut self) {
        if let Some(t) = &mut self.tiles {
            let _ = t.drain();
        }
    }

    /// A worker panicked: the board is dead.
    pub(super) fn is_poisoned(&self) -> bool {
        self.tiles.as_ref().is_some_and(|t| t.is_poisoned())
    }

    /// Allocate the arrays a job writes, before a worker can see it.
    fn arrays(&self, ds: &raster::DrawState) {
        draw::arrays(&self.store, ds);
    }

    /// Set up what the GL path made in `self.prims` and submit it, then empty it.
    fn flush(&mut self) {
        let (store, cfg, handle) = (&self.store, &self.cfg, &self.handle);
        draw::flush(&mut self.prims, &mut draw::Sink { counts: &mut self.raster, store, tiles: &mut self.tiles, make: &|| make_tiles(store, cfg, handle) });
    }

    /// A texel draw's header: the image words that follow in the stream, sized from the
    /// header and the unpack state, or the DMA packet that will carry them.
    fn texel_draw(&mut self, port: &BackPort<'_>, args: &[u32]) -> Reply {
        let tex = &mut self.contexts.select(port.context()).tex;
        let Some(h) = gl::texture::Header::parse(args) else { return Reply::Done };
        let Some(n) = h.image_words(&tex.unpack) else {
            self.tex_counts.unsupported_load += 1;
            return Reply::Done;
        };
        if h.dma {
            tex.pending = <[u32; 20]>::try_from(args).ok();
            return Reply::Done;
        }
        if n == 0 {
            let mut store = texture_exclusive(&mut self.tiles, &self.store);
            self.contexts.select(port.context()).tex.load(&mut store, args, &[], false, &mut self.tex_counts);
            return Reply::Done;
        }
        Reply::Data(n)
    }

    /// A texel draw's image words, in the stream, as bytes in the client's order.
    fn texel_words(&mut self, port: &BackPort<'_>, args: &[u32], words: &[u32]) {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
        let mut store = texture_exclusive(&mut self.tiles, &self.store);
        self.contexts.select(port.context()).tex.load(&mut store, args, &bytes, false, &mut self.tex_counts);
    }

    /// A texel read-back (token 0x052): the named level's texels from the texture arena, packed in the
    /// requested host format and type by the pixel packer under the pack record, with no header. There are two routes,
    /// chosen by the client from the size of the read (established): a read of more than 0x3ff0 bytes comes inside a
    /// select-feed bracket and returns by the bracket's output DMA; a smaller one is bare and returns on the return
    /// page from offset 8, with the completion word written last. The client has no timeout on the bare form, so
    /// every read is answered. A level that is not loaded answers zeros, and so does a format or type the packer does
    /// not know (the whole reply area is zeroed, then the completion word), counted. A read too big to build, or a bare
    /// one whose image would be larger than the page, is refused and counted: only the completion word is posted, or the
    /// bracket is refused. A read with no context or return page to answer on is counted.
    ///
    /// Luminance and luminance-alpha come from the sum of red, green and blue clamped at 1.0, as the pipe's colour path
    /// makes them, unless the texture holds one channel, which is read as it is (the table: stage selection established,
    /// the clamped sum inferred). Alpha is kept.
    fn texel_read(&mut self, port: &mut BackPort<'_>, args: &[u32]) {
        use crate::defs::{pixel::*, texture::storage_is_one_channel};
        self.tex_counts.reads += 1;
        let c = self.contexts.select(port.context());
        let header = gl::texture::ReadHeader::parse(args);
        let pack = c.gl.pix.pack;
        let bracket = c.x.bracket_open();
        // What the read answers with: the packed bytes and the row they step by, or nothing to pack.
        enum Answer {
            Image(Vec<u8>, u32),
            Zeros,
            TooBig,
        }
        let sized = header.and_then(|h| {
            let (_, stride) = gl::pixels::row_bytes(h.w as usize, h.format, h.ty, &pack)?;
            // The bytes the packer will build, which include the pack record's skips: all of them the guest's.
            let bytes = gl::pixels::packed_len(h.w as usize, h.h as usize, h.format, h.ty, 0, &pack).unwrap_or(u64::MAX);
            Some((h, stride, bytes))
        });
        let answer = match sized {
            None => {
                self.tex_counts.read_unsupported += 1;
                Answer::Zeros
            }
            Some((h, stride, bytes)) => {
                let texels = h.w as u64 * h.h as u64;
                if texels > gl::texture::MAX_READ_TEXELS || bytes > gl::texture::MAX_READ_BYTES || (!bracket && bytes > READ_REPLY_LIMIT as u64) {
                    self.tex_counts.read_oversize += 1;
                    Answer::TooBig
                } else {
                    let texels = match c.tex.read_level(self.store.cpu().texture(), &h) {
                        Some(t) => t,
                        None => {
                            self.tex_counts.read_missing += 1;
                            vec![[0.0; 4]; texels as usize]
                        }
                    };
                    let texels = match h.format {
                        FORMAT_LUMINANCE | FORMAT_LUMINANCE_ALPHA if !storage_is_one_channel(h.storage) => texels.into_iter().map(|[r, g, b, a]| [(r + g + b).min(1.0), 0.0, 0.0, a]).collect(),
                        FORMAT_LUMINANCE | FORMAT_LUMINANCE_ALPHA => texels.into_iter().map(|[r, _, _, a]| [r, 0.0, 0.0, a]).collect(),
                        _ => texels,
                    };
                    let image = gl::pixels::Image { w: h.w as usize, h: h.h as usize, plane: gl::pixels::Plane::Colour(texels) };
                    Answer::Image(gl::pixels::pack(&image, h.format, h.ty, 0, &pack).unwrap_or_default(), stride as u32)
                }
            }
        };
        if bracket {
            self.tex_counts.reads_bracketed += 1;
            match (answer, header) {
                (Answer::Image(bytes, row), Some(h)) => c.x.feed_image(row, h.h, bytes),
                // Nothing to describe to the bracket: a row of none refuses it.
                _ => c.x.feed_image(0, 0, Vec::new()),
            };
        } else if port.context().is_some() && port.return_page_valid() {
            match answer {
                Answer::Image(bytes, _) if bytes.len() <= READ_REPLY_LIMIT => port.post_return(8, &bytes),
                Answer::Zeros => port.post_return(8, &[0; READ_REPLY_LIMIT]),
                _ => port.post_return(8, &[]),
            };
        } else {
            self.tex_counts.read_unposted += 1;
        }
    }

    /// The texture tokens that are not an image: the load finish, binds and their records,
    /// the pixel-store parameters, and the ones nothing sends.
    fn texture_command(&mut self, port: &BackPort<'_>, selector: u32, args: &[u32]) {
        let c = self.contexts.select(port.context());
        match selector {
            TEXTURE_LOAD_BY_IDENTIFIER => self.tex_counts.finishes += 1,
            SET_TEXEL_STORE_PARAMETER | SET_PIXEL_STORE_PARAMETER_INTEGER_FORM => {
                if let [name, value] = *args {
                    c.tex.unpack.set(name, value);
                }
            }
            // The linear form (0x106) is the same five words; the record follows it as it does the other.
            BIND_TEXTURE_CURRENT_FORM | BIND_LINEAR_TEXTURE => c.tex.short_bind(args),
            BIND_2D_MIP_MAPPED_TEXTURE => {
                self.tex_counts.binds += 1;
                // A bind decodes a level loaded raw in place, which writes texture memory the tile workers
                // read; `record` asks for the store only then, so a bind of decoded levels waits for nothing.
                let (tiles, store) = (&mut self.tiles, &self.store);
                match c.tex.record(|| texture_exclusive(tiles, store), args, Default::default(), &mut self.tex_counts) {
                    Some(d) => c.gl.set_texture(Some(d)),
                    None => {
                        self.tex_counts.bind_refused += 1;
                        c.gl.set_texture(None);
                    }
                }
            }
            BIND_DETAIL_TEXTURE => {
                self.tex_counts.detail_binds += 1;
                if !c.tex.bind_detail(args) {
                    self.tex_counts.unmodelled += 1;
                }
            }
            BIND_3D_MIP_MAPPED_TEXTURE | BIND_3D_TEXTURE => {
                self.tex_counts.binds += 1;
                self.tex_counts.volume_binds += 1;
                // As for the 2D bind, the store is asked for only when a level is raw.
                let (tiles, store) = (&mut self.tiles, &self.store);
                match c.tex.volume_record(|| texture_exclusive(tiles, store), args, selector == BIND_3D_MIP_MAPPED_TEXTURE, Default::default()) {
                    Some(d) => c.gl.set_texture(Some(d)),
                    None => {
                        self.tex_counts.bind_refused += 1;
                        c.gl.set_texture(None);
                    }
                }
            }
            // Naming the bound texture by number, and the cache entry's bind and free, change
            // nothing the model keeps: the record's table found the image.
            BIND_TEXTURE_BY_IDENTIFIER | BIND_ARM_TEXTURE_CACHE_ENTRY | FREE_ARM_TEXTURE_CACHE_ENTRY => {}
            // Detail, the load set-up and the old-style bind: no
            // recording draws from them (or no software sends them); counted.
            _ => self.tex_counts.unmodelled += 1,
        }
    }

    /// Make the arrays a pixel operation reads or writes, and the draw state it runs under.
    fn pixel_state(&mut self, port: &BackPort<'_>) -> raster::DrawState {
        let screen = self.gl.screen();
        let c = self.contexts.select(port.context());
        let ds = c.gl.draw_state(screen);
        if let Some(l) = c.gl.layout.clone() {
            l.colour.chain(l.accumulation).for_each(|w| self.store.cpu().ensure(w as usize));
        }
        self.arrays(&ds);
        ds
    }

    /// glClear with the accumulation bit: the accumulation words to the clear value.
    fn clear_accumulation(&mut self, port: &BackPort<'_>) {
        self.drain();
        let ds = self.pixel_state(port);
        let c = self.contexts.select(port.context());
        gl::pixels::clear_accumulation(&c.gl, &mut self.pix_counts, &gl::pixels::Env { store: &self.store, ds });
    }

    /// A pixel-state token, which stores into the context, or a pixel operation, which waits for
    /// the drawing queued before it and runs inline: its image words or reply follow.
    fn pixel_command(&mut self, port: &mut BackPort<'_>, selector: u32, args: &[u32]) -> Reply {
        // The texel loads read the same pixel-store token (the recordings send no texel-store one).
        if selector == SET_PIXEL_STORE_PARAMETER_INTEGER_FORM {
            self.texture_command(port, selector, args);
        }
        if gl::pixels::is_state(selector) {
            let c = self.contexts.select(port.context());
            gl::pixels::command(&mut c.gl, &mut self.pix_counts, selector, args);
            return match gl::pixels::run_words(&c.gl, selector, args) {
                Some(n) if n > 0 => Reply::Data(n),
                _ => Reply::Done,
            };
        }
        self.drain();
        if let Some(n) = gl::pixels::run_words(&self.contexts.select(port.context()).gl, selector, args) {
            let c = self.contexts.select(port.context());
            if selector == DRAW_PIXEL_RECTANGLE_FROM_HOST_DATA && gl::pixels::Header::parse(args).is_some_and(|h| h.dma) {
                c.gl.pix.pending = <[u32; 8]>::try_from(args).ok();
                return Reply::Done;
            }
            if n > 0 {
                return Reply::Data(n);
            }
            self.pixel_data(port, selector, args, &[]);
            return Reply::Done;
        }
        let ds = self.pixel_state(port);
        let c = self.contexts.select(port.context());
        // A read inside a select-feed bracket goes to the bracket's buffer, whatever its size, and
        // the bracket's finish completes it; the return page is not written.
        if selector == READ_PIXEL_RECTANGLE_BACK_TO_HOST && c.x.bracket_open() {
            let env = gl::pixels::Env { store: &self.store, ds };
            match gl::pixels::read_dma(&c.gl, &mut self.pix_counts, &env, args) {
                Some((row, rows, bytes)) => c.x.feed_image(row as u32, rows, bytes),
                // Nothing to describe to the bracket: a row of none refuses it.
                None => c.x.feed_image(0, 0, Vec::new()),
            };
            return Reply::Done;
        }
        match gl::pixels::plane_command(&mut c.gl, &mut self.pix_counts, &gl::pixels::Env { store: &self.store, ds }, selector, args) {
            gl::pixels::Out::Reply(bytes) if port.context().is_some() && port.return_page_valid() => {
                port.post_return(PIXEL_REPLY_OFFSET, &bytes);
            }
            _ => {}
        }
        Reply::Done
    }

    /// The words behind a pixel-state or draw token: pixel map values, a pixel draw's image, a bitmap's.
    fn pixel_data(&mut self, port: &BackPort<'_>, selector: u32, args: &[u32], words: &[u32]) {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
        self.pixel_bytes(port, selector, args, &bytes, words);
    }

    fn pixel_bytes(&mut self, port: &BackPort<'_>, selector: u32, args: &[u32], bytes: &[u8], words: &[u32]) {
        use gl::pixels::{bitmap, draw, large_bitmap, load_map, Env, Header, Record};
        if matches!(selector, LOAD_PIXEL_MAP_FLOAT_VALUES | LOAD_PIXEL_MAP_UNSIGNED_32_BIT_VALUES | LOAD_PIXEL_MAP_UNSIGNED_16_BIT_VALUES) {
            let c = self.contexts.select(port.context());
            load_map(&mut c.gl, &mut self.pix_counts, selector, args, words);
            return;
        }
        // The workers exist before a draw so that its rectangle can run on them.
        if selector == DRAW_PIXEL_RECTANGLE_FROM_HOST_DATA && !self.store.is_gpu() {
            self.tiles();
        }
        self.drain();
        let ds = self.pixel_state(port);
        let c = self.contexts.select(port.context());
        let env = Env { store: &self.store, ds };
        let f = |w: u32| f32::from_bits(w);
        match selector {
            DRAW_PIXEL_RECTANGLE_FROM_HOST_DATA => {
                if let Ok(h) = <[u32; 8]>::try_from(args) {
                    draw(&mut c.gl, &mut self.pix_counts, &env, &h, bytes);
                    for t in self.pix_counts.notes.drain(..) {
                        self.handle.as_ref().inspect(|d| d.note(&t));
                    }
                }
            }
            DRAW_BITMAP_FROM_DISPLAY_LIST if args.len() == 8 => {
                let h = Header { w: args[0], h: args[1], format: crate::defs::pixel::FORMAT_COLOUR_INDEX, ty: crate::defs::pixel::TYPE_BITMAP, offset: 0, dma: false, row_mode: 0, column: 0 };
                let (xo, yo) = (f(args[2]), f(args[3]));
                // The fifth and sixth words are the origin plus the move.
                let image = &bytes[..bytes.len().min(args[7] as usize)];
                bitmap(&mut c.gl, &mut self.pix_counts, &env, &h, &Record { alignment: 1, ..Record::default() }, [xo, yo], [f(args[4]) - xo, f(args[5]) - yo], image);
            }
            DRAW_BITMAP => {
                if let Some(h) = large_bitmap(args) {
                    let rec = c.gl.pix.unpack_in_force();
                    bitmap(&mut c.gl, &mut self.pix_counts, &env, &h, &rec, [f(args[5]), f(args[6])], [f(args[7]), f(args[8])], bytes);
                }
            }
            _ => {}
        }
    }

    /// A DMA packet: the rows of a pixel write that announced them, read a
    /// line at a time into words (big-endian, as the programmed-I/O path
    /// sends them). A packet with no write waiting is unclaimed. A read that
    /// fails on the bus faults the packet and draws nothing.
    fn dma_rows(&mut self, port: &mut BackPort<'_>, io: u64, physical: bool, lines: u32, per_line: u32, pitch: u64) -> Reply {
        if let Some(args) = self.contexts.select(port.context()).tex.pending.take() {
            // A texel draw's image: its rows, `per_line` bytes each, exactly.
            let mut bytes = vec![0u8; (lines as u64 * per_line as u64) as usize];
            let ok = (0..lines as u64).all(|l| port.dma_read(io.wrapping_add(l.wrapping_mul(pitch)), physical, &mut bytes[(l * per_line as u64) as usize..][..per_line as usize]));
            if !ok {
                port.dma_fault();
                return Reply::Done;
            }
            self.tex_counts.dma_loads += 1;
            let mut store = texture_exclusive(&mut self.tiles, &self.store);
            self.contexts.select(port.context()).tex.load(&mut store, &args, &bytes, true, &mut self.tex_counts);
            return Reply::Done;
        }
        if let Some(args) = self.contexts.select(port.context()).gl.pix.pending.take() {
            // A pixel draw's image: its rows, `per_line` bytes each, as the stream would have carried them.
            let mut bytes = vec![0u8; (lines as u64 * per_line as u64) as usize];
            let ok = (0..lines as u64).all(|l| port.dma_read(io.wrapping_add(l.wrapping_mul(pitch)), physical, &mut bytes[(l * per_line as u64) as usize..][..per_line as usize]));
            if !ok {
                port.dma_fault();
                return Reply::Done;
            }
            self.pix_counts.dma_draws += 1;
            self.pixel_bytes(port, DRAW_PIXEL_RECTANGLE_FROM_HOST_DATA, &args, &bytes, &[]);
            return Reply::Done;
        }
        let x = &mut self.contexts.select(port.context()).x;
        let Some(owed) = x.dma_write_words() else {
            x.pixel_unexpected();
            return Reply::Unclaimed;
        };
        let surface = raster::surface(&mut self.tiles, &self.store, textport::COLOUR_WORD);
        let total = lines as u64 * per_line as u64;
        // The packet's bytes, held to what the write owes: more is dropped.
        let take = (total.min(owed as u64 * 4) as usize) / 4 * 4;
        let mut bytes = vec![0u8; take];
        let mut done = 0;
        for l in 0..lines as u64 {
            if done == take {
                break;
            }
            let n = (per_line as usize).min(take - done);
            if !port.dma_read(io.wrapping_add(l.wrapping_mul(pitch)), physical, &mut bytes[done..done + n]) {
                port.dma_fault();
                x.pixel_rows(&surface, &[]);
                return Reply::Done;
            }
            done += n;
        }
        let words: Vec<u32> = bytes.chunks_exact(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect();
        x.pixel_rows(&surface, &words);
        Reply::Done
    }

    fn handle_job(&mut self, port: &mut BackPort<'_>, job: Job<'_>) -> Reply {
        self.counts[JobKind::of(&job) as usize] += 1;
        // What reads or writes the store without a surface waits for the jobs queued before it.
        if drains_first(&job) {
            self.drain();
        }
        match job {
            // The commonest jobs first: a geometry command, by its selector's class.
            Job::Command { grammar: Grammar::Gl, selector, args, packed, .. } if gl::class(selector) == gl::Class::Geometry => {
                if selector == CLEAR_SELECTED_BUFFERS && args.first().is_some_and(|m| m & crate::defs::gl::ACCUM_BUFFER_BIT != 0) {
                    self.clear_accumulation(port);
                }
                let c = self.contexts.select(port.context());
                self.gl.command(&mut c.gl, selector, args, packed, &mut self.prims);
                self.flush();
            }
            // The drain above ran every earlier draw, so the tag follows them; no frame boundary is waited for.
            Job::Retrace { tag } => port.set_retrace_tag(tag),
            Job::DmaIn { io, physical, lines, per_line, pitch } => return self.dma_rows(port, io, physical, lines, per_line, pitch),
            Job::FirmwareStart { combination } => {
                // A power-up combination leaves the configured size; a later request 8 sets it.
                let frame = self.channels.start(combination);
                self.channels.take_frame();
                self.timing_generation.iter_mut().for_each(|g| *g += 1);
                self.sync_blank();
                if frame != self.cfg.managed {
                    crate::dlog!(LogModule::Kona, "kona: the combination set a managed area of {}x{}; the board keeps {}x{}", frame.0, frame.1, self.cfg.managed.0, self.cfg.managed.1);
                }
                port.set_managed_size(self.cfg.managed.0, self.cfg.managed.1);
                port.set_pixel_depth(self.cfg.reported_depth(self.channels.depth, self.cfg.managed));
            }
            Job::Command { grammar: Grammar::Gl, selector: CONFIGURE_FRAME_BUFFER_LAYOUT, args, .. } => {
                self.buffer_config(args, port.managed());
                if let Some((level, double, layout, samples)) = self.pending_config.take() {
                    let wide = layout.wide;
                    let gl = &mut self.contexts.select(port.context()).gl;
                    gl.configure(level, double, layout, samples);
                    // A level above 0 leaves the target alone, so it leaves the window's flag alone too.
                    if level == 0 && (gl.display_id as usize) < display::tables::IDS {
                        self.tables.lock().set_wide(gl.display_id, wide);
                    }
                }
            }
            Job::Command { grammar: Grammar::Gl, selector: DRAW_TEXELS_INTO_TEXTURE_MEMORY, args, .. } => return self.texel_draw(port, args),
            Job::Data { grammar: Grammar::Gl, selector: DRAW_TEXELS_INTO_TEXTURE_MEMORY, args, words } => self.texel_words(port, args, words),
            Job::Command { grammar: Grammar::Gl, selector: QUERY_TEXTURE_IMAGE, args, .. } => self.texel_read(port, args),
            Job::Command { grammar: Grammar::Gl, selector, args, .. } if gl::class(selector) == gl::Class::Query => {
                let c = self.contexts.select(port.context());
                let words = gl::query::answer(&mut c.gl, &mut self.query_counts, selector, args);
                // The reply: the count at byte 4, the words from byte 8, then the completion word.
                if words.len() >= gl::tally::LARGE_REPLY_WORDS {
                    self.query_counts.diverted += 1;
                } else if port.context().is_some() && port.return_page_valid() {
                    port.post_return(4, &gl::query::reply_bytes(&words));
                } else {
                    self.query_counts.unposted += 1;
                }
            }
            // A push-attributes token is a bracketed read-back whatever its mask: the client waits for the
            // completion word after every one.
            Job::Command { grammar: Grammar::Gl, selector: PUSH_ATTRIBUTE_STACK, args, .. } => {
                let c = self.contexts.select(port.context());
                let words = gl::query::push_attributes(&mut c.gl, &mut self.query_counts, args.first().copied().unwrap_or(0));
                if port.context().is_some() && port.return_page_valid() {
                    port.post_return(4, &gl::query::reply_bytes(&words));
                } else {
                    self.query_counts.unposted += 1;
                }
            }
            // A finish drains the pipe (above), and with its flag set it runs the read-back's start and
            // finish back to back, which is the completion the client's wait polls for
            // (inferred; the flag's meaning is inferred from the sender, which always sends 1).
            Job::Command { grammar: Grammar::Gl, selector: FINISH_DRAIN_PIPE_AND_SIGNAL_COMPLETION, args, .. } if args.first().is_some_and(|&f| f != 0) => {
                if port.context().is_some() && port.return_page_valid() {
                    port.post_return(4, &gl::query::reply_bytes(&[]));
                } else {
                    self.query_counts.unposted += 1;
                }
            }
            Job::Command { grammar: Grammar::Gl, selector: POP_ATTRIBUTE_STACK, .. } => {
                let c = self.contexts.select(port.context());
                gl::query::pop_attributes(&mut c.gl, &mut self.query_counts);
            }
            // The restart (token 0x1bc) reprograms the output DMA from the saved start words while a feed is active.
            // The client sends it when it registers the instruments buffer again, which the model does not
            // keep; the select and feedback passes here have no DMA channel to reprogram, so it changes nothing.
            Job::Command { grammar: Grammar::Gl, selector: RESTART_SELECT_OR_FEEDBACK, .. } => {}
            Job::Command { grammar: Grammar::Gl, selector: selector @ (SET_UP_HISTOGRAM | RESET_HISTOGRAM | SET_UP_MIN_MAX_TRACKING | RESET_MIN_MAX_TRACKING), args, .. } => {
                let t = &mut self.contexts.select(port.context()).gl.tally;
                match selector {
                    SET_UP_HISTOGRAM if !t.set_up_histogram(args) => self.gl.counts.note(selector),
                    RESET_HISTOGRAM => t.reset_histogram(),
                    RESET_MIN_MAX_TRACKING | SET_UP_MIN_MAX_TRACKING => t.reset_min_max(),
                    _ => {}
                }
            }
            Job::Command { grammar: Grammar::Gl, selector, args, .. } if gl::class(selector) == gl::Class::Mode => {
                let c = self.contexts.select(port.context());
                gl::query::mode_command(&mut c.gl, &mut self.query_counts, selector, args);
            }
            Job::Command { grammar: Grammar::Gl, selector, args, .. } if gl::class(selector) == gl::Class::Pixel => return self.pixel_command(port, selector, args),
            Job::Data { grammar: Grammar::Gl, selector, args, words } if gl::pixels::is_data(selector) => self.pixel_data(port, selector, args, words),
            Job::Data { grammar: Grammar::Gl, selector: LOAD_ONE_ENTRY_OF_ARM_TEXTURE_TABLE, args: &[slot], words } => {
                self.tex_counts.filter_tables += self.contexts.select(port.context()).tex.filter_table(slot, words) as u64;
            }
            Job::Command { grammar: Grammar::Gl, selector, args, .. } if gl::class(selector) == gl::Class::Texture => self.texture_command(port, selector, args),
            // The polygon stipple's 32 rows follow its command as a run the back end sizes.
            Job::Command { grammar: Grammar::Gl, selector: LOAD_POLYGON_STIPPLE_PATTERN, .. } => return Reply::Data(32),
            Job::Data { grammar: Grammar::Gl, selector: LOAD_POLYGON_STIPPLE_PATTERN, words, .. } => {
                if let Ok(rows) = <[u32; 32]>::try_from(words) {
                    self.contexts.select(port.context()).gl.set_polygon_stipple(rows);
                }
            }
            Job::Command { grammar: Grammar::Textport, selector, args, .. } => {
                let (tiles, store) = (&mut self.tiles, &self.store);
                self.textport.command(|| raster::surface(tiles, store, textport::COLOUR_WORD).store(), selector, args);
            }
            Job::Command { grammar: Grammar::Kernel, selector, args, .. } => {
                self.regions.note(selector, args);
                match (selector, args) {
                    // The kernel placing the current context's window: words 0 and 1 are the
                    // origin, 4 to 7 the clip rectangle (origin and size), each a halfword;
                    // words 2 and 3 hold the window's own size, which no draw reads.
                    (WINDOW_CLIP_SETUP, a) if a.len() == 11 => {
                        let shown = self.drawn_bank(a[9]);
                        let (signed, size) = (|w: u32| w as u16 as i16 as i32, |w: u32| w as u16 as i32);
                        let clip = Rect { x0: signed(a[4]), y0: signed(a[5]), x1: signed(a[4]) + size(a[6]), y1: signed(a[5]) + size(a[7]) };
                        {
                            if !raster::ops::Ownership::encode(a[9] as i32).1 {
                                self.gl.counts.odd_window_ids += 1;
                            }
                            // An index window's words are indices where the scan-out reads them: the entry's
                            // index width says where (see `Tables::window`).
                            let shift = match (a[9] as usize) < display::tables::IDS {
                                true => match self.tables.lock().snapshot().window(a[9] as usize) {
                                    display::tables::Window::Index8 { .. } => Some(8),
                                    display::tables::Window::Index12 { .. } => Some(4),
                                    _ => None,
                                },
                                false => None,
                            };
                            let gl = &mut self.contexts.select(port.context()).gl;
                            gl.place([signed(a[0]), signed(a[1])], clip, a[9], shown, a[10] != 0);
                            gl.set_index_window(shift);
                            // Only a context with a layout speaks for the window: the X server's has none.
                            if let (Some(l), true) = (&gl.layout, (a[9] as usize) < display::tables::IDS) {
                                self.tables.lock().set_wide(a[9], l.wide);
                            }
                        }
                    }
                    (WINDOW_READ_CLIP_SET_UP, a) if a.len() == 3 => self.contexts.select(port.context()).gl.move_to(a[0] as u16 as i16 as i32, a[1] as u16 as i16 as i32),
                    // A swap: the window's id, the display id and the mode. The low bit of
                    // the display's mode byte is the back buffer being shown (the X server's
                    // case split, established); that this command's third word is that same
                    // byte is inferred from the recorded swaps, which set it to 0 and 1
                    // alternately.
                    (DISPLAY_MODE_BYTE, &[window, id, mode]) if window != 0 => {
                        port.swap_consumed();
                        // A latched swap shows at the retrace, but the pipe is past it: draws after
                        // it already go to the other buffer.
                        if self.latch {
                            self.contexts.swapped(id, (mode & 1) as u8);
                            self.swaps.push((id, (mode & 1) as u8));
                        } else {
                            self.show_bank(id, (mode & 1) as u8);
                        }
                    }
                    (LOAD_ONE_ENTRY_OF_DISPLAY_ID_TABLE, &[id, word]) => self.tables.lock().load_did(id, word),
                    (DISPLAY_MODE_BYTE, &[0, id, mode]) => self.tables.lock().load_mode(id, mode),
                    _ => {}
                }
                let c = self.contexts.select(port.context());
                let x = &mut c.x;
                if !x.command(selector, args) {
                    if x::fill::paints(selector) {
                        let surface = raster::surface(&mut self.tiles, &self.store, textport::COLOUR_WORD);
                        x.draw_command(&surface, selector, args);
                    } else if x::fill::is_draw(selector) {
                        // A data token only collects words for the paint that follows.
                        x.collect_command(selector, args);
                    } else if x::pixel::is_pixel(selector) {
                        let surface = raster::surface(&mut self.tiles, &self.store, textport::COLOUR_WORD);
                        let answered = port.context().is_some() && port.return_page_valid();
                        match x.pixel_command(&surface, selector, args, answered) {
                            x::pixel::Next::Nothing => {}
                            x::pixel::Next::Words(n) => return Reply::Data(n),
                            x::pixel::Next::Dma => {}
                            x::pixel::Next::Return(data) => {
                                if answered {
                                    port.post_return(PIXEL_REPLY_OFFSET, &data);
                                }
                            }
                        }
                    }
                }
                match selector {
                    START_SELECT_FEEDBACK_RETURN_DMA => {
                        x.feed_start(args, port.context().is_some());
                        if let (Some(&bytes), true) = (args.get(2), port.context().is_some()) {
                            c.gl.feed.start(bytes);
                        }
                    }
                    // A bracket opened in a select or feedback mode takes the pass's records; the client
                    // switches the mode before it finishes the one it leaves.
                    FINISH_SELECT_FEEDBACK_WITH_EVENT_CODE if c.gl.feed.bracket => {
                        let echo = args.get(1).copied().unwrap_or(0);
                        let (words, overflow) = c.gl.feed.take();
                        let buffer = x.feed_buffer();
                        self.query_counts.overflows += overflow as u64;
                        self.query_counts.feedback_values += words.len() as u64;
                        let mut remaining = buffer.map_or(0, |b| b.3);
                        if let Some((io, pitch, line, total)) = buffer {
                            let mut data: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
                            data.truncate(total);
                            let done = x::pixel::FeedDone { io, pitch, line, data, echo };
                            if write_lines(port, &done) {
                                remaining = total - done.data.len();
                            } else {
                                crate::dlog!(crate::devlog::LogModule::Kona, "kona: select or feedback buffer not written");
                            }
                        }
                        if port.reason_page_valid() {
                            port.post_reason_words(FINISH_SELECT_FEEDBACK_WITH_EVENT_CODE, &[0x100, echo, remaining as u32, if overflow { gl::query::OVERFLOW_BIT } else { 0 }]);
                        }
                    }
                    FINISH_SELECT_FEEDBACK_WITH_EVENT_CODE => {
                        if let Some(done) = x.feed_finish(args) {
                            // As the recorder's model does: a read that cannot be
                            // written, or a finish with no reason page to post to,
                            // posts no completion. It is counted and logged.
                            if port.reason_page_valid() && write_lines(port, &done) {
                                port.post_reason_words(FINISH_SELECT_FEEDBACK_WITH_EVENT_CODE, &[0x100, done.echo, 0, 0]);
                            } else {
                                x.bracket_unposted();
                                crate::dlog!(crate::devlog::LogModule::Kona, "kona: read bracket's {} bytes not written or no reason page; no completion posted", done.data.len());
                            }
                        }
                    }
                    _ => {}
                }
                // A stipple store's rows follow it as a run the back end sizes.
                if selector == x::stipple::X_STORE_STIPPLE && x.stipple.pending_rows() != 0 {
                    return Reply::Data(x.stipple.pending_rows());
                }
            }
            Job::Data { grammar: Grammar::Kernel, selector: LOAD_GAMMA_TABLE_ENTRIES, args: &[start, _], words } => self.tables.lock().load_gamma(start, words),
            Job::Data { grammar: Grammar::Kernel, selector: LOAD_COLOUR_MAP_ENTRIES, args: &[start, _], words } => self.tables.lock().load_colours(start, words),
            Job::Data { grammar: Grammar::Kernel, selector: x::stipple::X_STORE_STIPPLE, words, .. } => self.contexts.select(port.context()).x.stipple.rows(words),
            Job::Data { grammar: Grammar::Kernel, selector: x::pixel::X_PIXEL_WRITE, words, .. } => {
                let surface = raster::surface(&mut self.tiles, &self.store, textport::COLOUR_WORD);
                self.contexts.select(port.context()).x.pixel_rows(&surface, words);
            }
            Job::Data { grammar: Grammar::Kernel, selector: LOAD_CURSOR_IMAGE_BLOCK, args: &[at], words } => self.tables.lock().load_cursor(at, words),
            Job::Indirect { selector, value } => self.tables.lock().indirect(selector, value),
            Job::Video { command: VIDEO_DAC_CURSOR_LOAD, data } => {
                self.dac_cursor_loads += 1;
                match display::dac_cursor::DacCursor::from_request(data) {
                    Some(c) => self.tables.lock().load_dac_cursor(c),
                    None => self.dac_cursor_refused += 1,
                }
            }
            Job::Video { command, data } => {
                // A channel's timing is the one it shows: a dependent channel follows its source's.
                let timings = |c: &display::channels::Channels| (0..c.channel.len()).map(|i| (c.channel[i].enabled, c.shown(i), c.channel[c.shown(i)].timing)).collect::<Vec<_>>();
                let before = timings(&self.channels);
                // The option board's side of the request first: what the firmware does on the display bus, and
                // whether its channel exists for the channel setters that follow.
                let from_board = self.option.request(command, data);
                if let Some(drive) = self.option.take_drive_change() {
                    port.swap_ready_drive(drive);
                }
                self.channels.set_option_channel(self.option.present());
                // The screen is the area the store holds: a set-up past it is refused whole.
                let screen = self.cfg.managed;
                if command == VIDEO_SETUP_FRAME_BUFFER && (data.first().copied().unwrap_or(0) > screen.0 || data.get(1).copied().unwrap_or(0) > screen.1) {
                    crate::dlog!(LogModule::Kona, "kona: a managed area of {:?} is past the {}x{} the board holds; refused", &data[..data.len().min(2)], screen.0, screen.1);
                } else {
                    self.channels.set(command, data);
                }
                if let Some(((width, height), depth)) = self.channels.take_frame() {
                    port.set_managed_size(width, height);
                    port.set_pixel_depth(self.cfg.reported_depth(Some(depth), (width, height)));
                }
                let option = self.channels.option_index();
                let blanked = command == VIDEO_CHANNEL_BLANKING && data.get(1).is_some_and(|&b| b != 0);
                if blanked && option.is_some() && option == self.channels.physical(data[0]) {
                    self.option.blank_channel();
                }
                for (i, (was, now)) in before.iter().zip(timings(&self.channels)).enumerate() {
                    if *was != now {
                        self.timing_generation[i] += 1;
                    }
                }
                self.sync_blank();
                // A Get's reply: the id, the data and their sum from byte 8, then the ready word.
                let set: Vec<(usize, u32)> = from_board.map(|w| (0, w)).into_iter().chain(self.option.reply_tail(command, data.first().copied().unwrap_or(0))).collect();
                if let Some(reply) = self.channels.reply_with(command, data, &set) {
                    port.post_return(VIDEO_REPLY_OFFSET, &reply);
                }
            }
            Job::Context(e) => {
                // A slot activated afresh starts from power-on: its levels give their texture memory back first,
                // after the workers that may be reading it are done.
                if let super::job::ContextEvent::Activated { slot, fresh: true } = e {
                    if slot < CONTEXT_SLOTS && self.contexts.select(Some(slot)).tex.holds() {
                        let mut store = texture_exclusive(&mut self.tiles, &self.store);
                        self.contexts.select(Some(slot)).tex.release(&mut store);
                    }
                }
                self.contexts.event(e)
            }
            Job::Bitmap { header, payload } => {
                let surface = raster::surface(&mut self.tiles, &self.store, textport::COLOUR_WORD);
                self.textport.bitmap(surface.store(), header, payload)
            }
            _ => {}
        }
        Reply::Done
    }
}

fn activity(handle: &Option<DisplayHandle>) -> Option<Arc<dyn tiles::Activity>> {
    handle.clone().map(|h| Arc::new(h) as Arc<dyn tiles::Activity>)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod region_tests {
    use super::*;

    #[test]
    fn region_commands_are_counted_with_their_sizes() {
        let mut r = RegionCounts::default();
        r.note(PIPE_MEMORY_RESERVE, &[2, 9, 0, 1]);
        r.note(PIPE_MEMORY_COPY_DOWN, &[2, 0, 0, 0]);
        r.note(PIPE_MEMORY_SWAP_OUT, &[3, 0, 4, 0x400, 1, 0x20, 0x9000, 0x102]);
        r.note(PIPE_MEMORY_SWAP_IN, &[3, 0x10, 2, 0x400, 1, 0x20]);
        let seen = r.clone();
        r.note(PIPE_MEMORY_RESERVE + 0x400, &[]);
        r.note(0x154, &[]);
        assert_eq!(r, seen, "a command that is no region command counts nothing");
        assert_eq!(r, RegionCounts { placed: 1, copy_downs: 1, swapped_out: 1, swapped_in: 1, bytes_out: 4096, bytes_in: 2048 });
    }
}
