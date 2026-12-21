//! CRIME's rendering engine (RE): the interface buffer, the pixel pipeline
//! (points, lines, rectangles, triangles, pixel transfers) and the memory
//! transfer engine (MTE).
//!
//! The RE draws into RAM through its own tile tables; like GBE it is a DMA
//! master on the memory controller and does not see the CPU's caches. It
//! runs on its own host thread (`CRIME-RE`): the CPU's register writes are
//! queued for it in order, and each primitive or MTE transfer runs to
//! completion there, writing RAM through [`RamWindow::write`] so jitv2's page
//! generations see it. With more than one thread (`[graphics] threads`) the
//! engine's thread sets primitives up and walks them, and a pool of workers
//! draws their blocks (`bins`). A status read waits a bounded time for
//! queued primitives and answers busy until every queued MTE transfer is
//! done. RAM is the only store. The fragment JIT is planned in
//! `clanker/plans/crime-tiled-raster.md`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub(crate) use crate::ram::{Ram, RamHost, Run, Scope};

/// The engine's stateless operations: pixel formats, blending, logic ops and the like.
pub(crate) struct Re;

mod bins;
mod block;
mod state;
pub mod jit;
mod line;
mod mte;
mod pipe;
mod regs;
mod tiles;
mod tri;
mod texture;
mod xfer;
#[cfg(test)]
mod tests;

pub use jit::{report as jit_report, set_mode as jit_set_mode, store as jit_store, MODE_ASYNC, MODE_OFF, MODE_SYNC};
pub use texture::{TEX_ENV_TRUNC, TEX_TRUNC, TEX_WEIGHT_BITS};

/// End the process-wide Cranelift compiler thread, if one runs (feature `jit`), after the
/// requests it has queued. A later kernel request starts it again.
pub fn jit_shutdown() {
    jit::store().shutdown();
}

pub use regs::re_reg;
use re_reg::*;
use texture::*;
use pipe::*;
use tiles::*;
use bins::*;
use block::*;
use line::*;
use tri::{cmp_fn, div_floor, gl_fixed, Edges, TriFrag, ZBUF};
use texture::tex_coord;

/// A GL vertex coordinate: 13.6 fixed point in the low 23 bits (CRIME 1.5
/// spec). IRIX's GL writes floats biased by 2^17, whose mantissa holds
/// exactly that; perfly's panel text writes the fixed-point value itself
/// (0x00844140 for 4357.0), which read as a float is a denormal. For the
/// trace's display only: the pipe works in 1/64 pixel (`tri::gl_fixed`).
pub fn gl_coord(w: u32) -> f64 {
    (w & 0x7f_ffff) as f64 / 64.0
}

/// How Gouraud gradients are read: their fraction bits and which vertex the
/// start colour belongs to (3: the traversal's start point, the default).
/// The replay test can try others (IRIS_CRIME_GOURAUD).
static GOURAUD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(12 << 8 | 3);

/// `re dither off` turns dithering off for comparing renderings; on by default.
pub static DITHER_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn gouraud_model() -> (u32, usize) {
    let v = GOURAUD.load(std::sync::atomic::Ordering::Relaxed);
    (v >> 8, (v & 0xff) as usize)
}


const RE_WORDS: usize = 0x6000 / 4;
/// Threads the engine draws on unless told otherwise (`set_threads`): its
/// own and two workers.
const DEFAULT_THREADS: u32 = 3;
/// Bin size in pixels unless told otherwise.
const DEFAULT_BIN: u32 = 32;

/// State only the engine's thread touches (the raster thread; with no
/// thread started, whoever drives the engine, one caller at a time): the
/// render-state ring, the block accumulator, the copy scratch. Workers see
/// what it holds only through pointers a primitive carries, published by
/// the release store that queues the primitive, and nothing is written
/// again until that primitive has retired: no lock.
pub(super) struct RasterCell<T>(std::cell::UnsafeCell<T>);

// SAFETY: see above.
unsafe impl<T> Sync for RasterCell<T> {}

impl<T> RasterCell<T> {
    pub(super) fn new(v: T) -> Self {
        RasterCell(std::cell::UnsafeCell::new(v))
    }

    /// The value, on the engine's thread, for one short use that takes no
    /// other borrow of it.
    #[allow(clippy::mut_from_ref)]
    #[inline(always)]
    pub(super) fn raster(&self) -> &mut T {
        // SAFETY: only the engine's thread calls this, and no use of the
        // result outlives the statement or block that took it while
        // another is taken.
        unsafe { &mut *self.0.get() }
    }
}

/// Pixels a copy reads before it writes, a band at a time (`banded_copy`):
/// 8 MB, more than any screen.
const SCRATCH_PX: usize = 2 << 20;

/// Different things not modelled that `re notes` lists (counted past that,
/// but not listed).
const NOTES: usize = 64;

/// One thing not modelled: its text's hash, count and text (cut at 96
/// bytes).
#[derive(Clone, Copy)]
struct Note {
    hash: u64,
    count: u64,
    text: [u8; 96],
    text_len: usize,
}

struct Notes {
    list: [Note; NOTES],
    len: usize,
}

impl Default for Notes {
    fn default() -> Self {
        Notes { list: [Note { hash: 0, count: 0, text: [0; 96], text_len: 0 }; NOTES], len: 0 }
    }
}

/// FNV-1a over formatted text.
struct NoteHash(u64);

impl std::fmt::Write for NoteHash {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        for b in s.bytes() {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
        Ok(())
    }
}

/// Formatted text into a fixed buffer, cut where it is full.
struct NoteText<'a> {
    buf: &'a mut [u8; 96],
    len: usize,
}

impl std::fmt::Write for NoteText<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}
/// Idle everywhere, interface buffer empty.
const RE_STATUS_IDLE: u32 = 0x1e00_0000;
/// Entries the interface buffer holds here: far more than CRIME's, so the
/// CPU seldom waits on the engine (as the other boards' GFIFOs do).
const IB_DEPTH: usize = 65536;
/// CRIME's own interface buffer depth, the most software is shown.
const IB_HW_DEPTH: usize = 64;
/// The interface buffer level field of the status word (24:18).
const RE_STATUS_IB_LEVEL_SHIFT: u32 = 18;
/// How long a status read waits for a busy engine before it answers.
///
/// A guest polls the status word in a loop timed in its own microseconds
/// (`us_delay`), and the engine runs on its own host thread. Without a pause
/// the guest's clock races ahead of the engine: IRIX's early console setup
/// waits for the interface buffer to empty for about 4096 polls, which a CPU
/// that is not drawing anything gets through long before the engine drains a
/// startup queue, and the kernel then panics (a read TLB miss at
/// 0xff800000). A poll is the guest waiting for the engine anyway, so
/// spending that wait on the engine costs no overlap.
///
/// The first read after a write waits this long: software that only checks
/// for room in the buffer goes on drawing while the engine works.
const RE_STATUS_POLL_WAIT: std::time::Duration = std::time::Duration::from_micros(100);
/// How long a status read waits when the read before it also found the
/// engine busy and nothing was written since: the guest is in a loop waiting
/// for the engine.
///
/// The first wait alone gave a waiting loop 4096 x 100 us, about 0.4 s of
/// host time. That covered the engine on an idle host, but not one whose
/// thread was kept off a processor: on a loaded host IRIX panicked in early
/// console setup on a 400 MHz R12000 O2 in five boots of eleven, and holding
/// the engine for 2 to 3 s while the kernel waited brought the same panic
/// with either R12000 revision. A wait that ends when the engine goes idle
/// costs nothing on an idle host; the bound only keeps a wedged engine from
/// holding the CPU for good.
const RE_STATUS_LOOP_WAIT: std::time::Duration = std::time::Duration::from_millis(20);

mod draw {
    pub const GL: u32 = 1 << 22;
    pub const PIXEL_XFER: u32 = 1 << 21;
    pub const SCISSOR: u32 = 1 << 20;
    pub const LINE_STIPPLE: u32 = 1 << 19;
    pub const POLY_STIPPLE: u32 = 1 << 18;
    pub const OPAQUE_STIPPLE: u32 = 1 << 17;
    pub const SHADE: u32 = 1 << 16;
    pub const TEXTURE: u32 = 1 << 15;
    pub const FOG: u32 = 1 << 14;
    pub const ANTIALIAS_LINE: u32 = 1 << 12;
    pub const ALPHA_TEST: u32 = 1 << 11;
    pub const BLEND: u32 = 1 << 10;
    pub const DEPTH_TEST: u32 = 1 << 2;
    pub const STENCIL_TEST: u32 = 1 << 0;
    pub const DEPTH_MASK: u32 = 1 << 1;
    pub const LOGIC_OP: u32 = 1 << 9;
    /// Dithering, set by GL (on by default in OpenGL). The spec's table
    /// swaps this with LOGIC_OP: see clanker/devices/ip32-o2-bringup-log.md.
    pub const DITHER: u32 = 1 << 8;
    pub const PLANE_MASK: u32 = 1 << 7;
}

/// CRIME's host interface buffer: register writes in order from the CPU to
/// the engine's thread, `(offset | WIDE for a 64-bit write, value)`. Far
/// deeper than CRIME's 64 entries, with the status word showing software no
/// more than those (see `read_reg`). Software that reuses memory the engine
/// reads waits for the idle bits, which stay clear until everything queued
/// is done. (An early asynchronous engine with a 64K queue but no busy
/// status drew icons from a staging buffer the X server had reused.)
type IntfBuf = crate::gfifo::GFifo<IB_DEPTH>;

/// Marks a 64-bit write in the interface buffer (offsets are below 0x8000).
const WIDE: u32 = 1 << 31;

/// The runs of RAM the windows wrote, left by the threads that drew them
/// until the shell publishes them (`Engine::publish`).
#[derive(Default)]
pub(super) struct Sink(Mutex<Vec<Run>>);

impl Sink {
    /// Take what `w` recorded at its last `end`.
    #[inline]
    pub(super) fn deposit<M: Ram>(&self, w: &mut M) {
        if w.runs_pending() {
            let mut v = Vec::new();
            w.take_runs(&mut v);
            self.0.lock().unwrap().append(&mut v);
        }
    }
}

/// The engine's window for one primitive: its writes are published to the
/// sink when it ends.
pub(super) struct EngineDraw<'a, M: Ram> {
    w: &'a mut M,
    sink: &'a Sink,
}

impl<M: Ram> std::ops::Deref for EngineDraw<'_, M> {
    type Target = M;
    fn deref(&self) -> &M {
        self.w
    }
}

impl<M: Ram> std::ops::DerefMut for EngineDraw<'_, M> {
    fn deref_mut(&mut self) -> &mut M {
        self.w
    }
}

impl<M: Ram> Drop for EngineDraw<'_, M> {
    fn drop(&mut self) {
        self.w.end();
        self.sink.deposit(self.w);
    }
}

/// Why [`Engine::export_state`], [`Engine::import_state`] or [`Engine::reset`] refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StateError {
    /// The engine's thread is running: halt or stop it first.
    Running,
    /// The words are not an exported state of this engine.
    Malformed,
}

/// The layout version of [`Engine::export_state`]'s words.
const STATE_VERSION: u32 = 1;

/// CRIME's rendering engine over a host's RAM: register writes queue, its threads draw.
pub struct Engine<H: RamHost> {
    /// On a cache line of its own: the engine locks it for every entry,
    /// and the CPU's side writes the fields around it on every store.
    regs: crossbeam_utils::CachePadded<Mutex<Vec<u32>>>,
    /// The tile TLBs decoded, one copy (`TileTable`).
    tiles: TileTable,
    /// Render-state versions (`state.rs`), and whether a write has changed
    /// the render state since the current one was taken.
    states: RasterCell<state::StateRing>,
    /// Versions started, for `re status`.
    state_versions: std::sync::atomic::AtomicU64,
    state_dirty: std::sync::atomic::AtomicBool,
    /// Memory: the engine draws without the memory's lock, as the CPU reads
    /// and writes it. Only the engine's thread takes this.
    win: RasterCell<H::Window>,
    /// The host, and where the windows' writes wait to be published.
    host: Arc<H>,
    sink: Arc<Sink>,
    /// Threads the engine draws on in all, and the bin size (`set_threads`),
    /// taken when it first starts.
    threads: std::sync::atomic::AtomicU32,
    bin: std::sync::atomic::AtomicU32,
    /// The workers, with more than one thread.
    pool: std::sync::OnceLock<Arc<Pool>>,
    /// What the guest asked for that is not modelled, with counts, so a
    /// missing primitive shows up instead of drawing nothing silently.
    unhandled: Mutex<Notes>,
    /// The block accumulator lent to each line or point (`take_acc`).
    acc: RasterCell<BlockAcc>,
    /// Where a copy holds what it read before it writes (`banded_copy`).
    /// A copy drains the pipe first, so there is only ever one.
    scratch: RasterCell<Box<[u32]>>,
    /// The kernel context of a primitive drawn on this thread alone, and
    /// where the current primitive's goes (this, or its pool slot's).
    solo_ctx: Box<jit::SoloCtx>,
    next_ctx: std::sync::atomic::AtomicPtr<jit::Ctx>,
    next_sctx: std::sync::atomic::AtomicPtr<jit::SCtx>,
    /// Primitives run, for the end-of-run report.
    drawn: std::sync::atomic::AtomicU64,
    /// Primitives the interpreter drew because no kernel covered them (or kernels are off).
    interp_draws: std::sync::atomic::AtomicU64,
    /// Test aid: the engine's thread waits this many microseconds before
    /// each MTE transfer, as if the host had kept it off a processor. It
    /// opens the window of the race a status read guards against (see
    /// `read_reg_now`) on any host; zero waits not at all.
    transfer_lag: std::sync::atomic::AtomicU64,
    /// The engine runs on its own thread ([`Self::start`]), working
    /// through the writes the CPU leaves in `ib`, as the real one works
    /// through its interface buffer while the CPU runs on. A write that
    /// finds the buffer full, and a register read while the engine is busy,
    /// report busy: the CPU retries them, taking interrupts meanwhile.
    ib: Box<IntfBuf>,
    /// The engine is carrying out a write it has taken from `ib`.
    busy: std::sync::atomic::AtomicBool,
    /// The last status read found the engine busy, and the CPU has written
    /// nothing since: a further status read is a guest waiting in a loop.
    /// Host pacing only, not CRIME state, so a snapshot does not keep it.
    polled_busy: std::sync::atomic::AtomicBool,
    /// MTE transfers the CPU has queued, and those the engine has carried
    /// out: a status read answers only once the second has caught up (see
    /// `read_reg_now`). Host pacing too. `done` can lead for a moment, as the
    /// count is raised after the push, and the `>=` test absorbs that.
    transfers_queued: std::sync::atomic::AtomicU64,
    transfers_done: std::sync::atomic::AtomicU64,
    asleep: std::sync::atomic::AtomicBool,
    started: std::sync::atomic::AtomicBool,
    /// Set by [`Self::stop`]: the engine's thread ends once the buffer is
    /// empty.
    quit: std::sync::atomic::AtomicBool,
    /// Set by [`Self::halt`]: the engine's thread ends after the write it is on, leaving the rest queued.
    halt: std::sync::atomic::AtomicBool,
    engine: Mutex<Option<std::thread::Thread>>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl<H: RamHost> Engine<H> {
    /// An engine over `host`'s RAM, or None if it has no window to give.
    pub fn new(host: Arc<H>) -> Option<Self> {
        let win = host.window()?;
        let regs = Self::initial_regs();
        Some(Self {
            regs: crossbeam_utils::CachePadded::new(Mutex::new(regs)),
            tiles: TileTable::new(),
            states: RasterCell::new(state::StateRing::new()),
            state_versions: std::sync::atomic::AtomicU64::new(0),
            state_dirty: std::sync::atomic::AtomicBool::new(true),
            // Built in place: by way of the stack, a debug build's 1 MB
            // ring overflows a 2 MB test thread.
            // SAFETY: a zeroed GFifo is what `GFifo::new` returns.
            ib: unsafe { Box::<IntfBuf>::new_zeroed().assume_init() },
            busy: std::sync::atomic::AtomicBool::new(false),
            polled_busy: std::sync::atomic::AtomicBool::new(false),
            transfers_queued: std::sync::atomic::AtomicU64::new(0),
            transfers_done: std::sync::atomic::AtomicU64::new(0),
            asleep: std::sync::atomic::AtomicBool::new(false),
            started: std::sync::atomic::AtomicBool::new(false),
            quit: std::sync::atomic::AtomicBool::new(false),
            halt: std::sync::atomic::AtomicBool::new(false),
            engine: Mutex::new(None),
            worker: Mutex::new(None),
            win: RasterCell::new(win),
            host,
            sink: Arc::new(Sink::default()),
            threads: std::sync::atomic::AtomicU32::new(DEFAULT_THREADS),
            bin: std::sync::atomic::AtomicU32::new(DEFAULT_BIN),
            pool: std::sync::OnceLock::new(),
            unhandled: Mutex::new(Notes::default()),
            acc: RasterCell::new(BlockAcc::reserve()),
            scratch: RasterCell::new(vec![0; SCRATCH_PX].into_boxed_slice()),
            solo_ctx: Box::new(jit::SoloCtx(std::cell::UnsafeCell::new(jit::Ctx::default()))),
            next_ctx: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            next_sctx: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            drawn: std::sync::atomic::AtomicU64::new(0),
            interp_draws: std::sync::atomic::AtomicU64::new(0),
            transfer_lag: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Wait `us` microseconds before each MTE transfer (a test aid).
    pub fn set_transfer_lag(&self, us: u64) {
        self.transfer_lag.store(us, std::sync::atomic::Ordering::Relaxed);
    }

    /// Draw on `threads` threads in all (at least 1: the engine's own
    /// thread does everything), the workers owning bins `bin` pixels square
    /// (32 to 128). Before [`Self::start`].
    pub fn set_threads(&self, threads: usize, bin: u32) {
        use std::sync::atomic::Ordering::Relaxed;
        self.threads.store(threads.clamp(1, 256) as u32, Relaxed);
        self.bin.store(bin, Relaxed);
    }

    /// Start the engine's thread and, with more than one thread, its workers; works again
    /// after `stop` or `halt`, with the threads and bins the first start chose.
    pub fn start(self: &Arc<Self>) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.started.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        self.quit.store(false, Relaxed);
        self.halt.store(false, Relaxed);
        let threads = self.threads.load(Relaxed) as usize;
        if threads > 1 {
            self.pool.get_or_init(|| Pool::new(threads - 1, self.bin.load(Relaxed), self.sink.clone())).spawn(&self.host);
        }
        let re = self.clone();
        let worker = std::thread::Builder::new()
            .name("CRIME-RE".into())
            .spawn(move || {
                re.host.thread_enter("CRIME-RE");
                re.run();
                re.host.thread_exit();
            })
            .expect("CRIME-RE thread");
        *self.engine.lock().unwrap() = Some(worker.thread().clone());
        *self.worker.lock().unwrap() = Some(worker);
    }

    /// Carry out everything queued, then end and join the threads. Waits only for the
    /// engine's own work (up to `IB_DEPTH` writes), never on anything a guest can hold.
    pub fn stop(&self) {
        self.end(false);
    }

    /// End and join the threads after the write in hand and the primitives the workers
    /// already hold (at most 1024), leaving later writes queued for `export_state` or `start`.
    pub fn halt(&self) {
        self.end(true);
    }

    fn end(&self, abandon: bool) {
        let Some(worker) = self.worker.lock().unwrap().take() else { return };
        if abandon {
            self.halt.store(true, std::sync::atomic::Ordering::SeqCst);
        } else {
            self.quit.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        worker.thread().unpark();
        let _ = worker.join();
        if let Some(pool) = self.pool.get() {
            pool.stop(&mut *self.draw());
        }
        *self.engine.lock().unwrap() = None;
        self.started.store(false, std::sync::atomic::Ordering::Release);
    }

    /// The engine's window for one primitive.
    pub(super) fn draw(&self) -> EngineDraw<'_, H::Window> {
        let w = self.win.raster();
        w.begin();
        EngineDraw { w, sink: &self.sink }
    }

    /// Give the host the RAM runs written since the last call (`RamHost::publish`), coalesced.
    /// The shell picks the moment; the engine never calls it.
    pub fn publish(&self) {
        let mut runs = std::mem::take(&mut *self.sink.0.lock().unwrap());
        if runs.is_empty() {
            return;
        }
        runs.sort_unstable_by_key(|r| r.loc);
        let mut merged: Vec<Run> = Vec::with_capacity(runs.len());
        for r in runs {
            match merged.last_mut() {
                Some(m) if r.loc <= m.loc + m.len => m.len = m.len.max(r.loc + r.len - m.loc),
                _ => merged.push(r),
            }
        }
        self.host.publish(&merged);
    }

    /// Wait until the workers have drawn every primitive queued: before
    /// anything else on the engine's thread reads or writes memory.
    pub(super) fn fence(&self) {
        if let Some(pool) = self.pool.get() {
            pool.drain(&mut *self.draw());
        }
    }

    /// With the interface buffer empty: whether the workers are done, after
    /// drawing a bin of theirs if there is one ready.
    fn pool_done(&self) -> bool {
        let Some(pool) = self.pool.get() else { return true };
        if pool.idle() {
            return true;
        }
        pool.help(&mut *self.draw());
        pool.idle()
    }

    /// The engine's thread: carry out each write in order. With none left
    /// it spins for `IDLE_SPIN` before it sleeps: drivers draw a little and
    /// wait for idle, over and over, and waking a parked thread (tens of
    /// microseconds on macOS) cost a GL clear a fifth of its speed. The spin
    /// backs off between looks: looking without pause took the buffer's
    /// tail away from the CPU on every write and lost a fifth of small
    /// triangles.
    fn run(&self) {
        use std::sync::atomic::Ordering::*;
        const IDLE_SPIN: std::time::Duration = std::time::Duration::from_micros(250);
        let backoff = crossbeam_utils::Backoff::new();
        let mut busy = false;
        let mut idle_since = None;
        loop {
            if self.halt.load(Relaxed) {
                // Between writes: let the workers finish what they were given.
                while busy && !self.pool_done() {
                    backoff.spin();
                }
                self.ib.flush_head();
                self.busy.store(false, Release);
                if busy {
                    self.host.busy(false);
                }
                return;
            }
            let Some((a, val)) = self.ib.peek() else {
                self.ib.flush_head();
                // Busy until the workers have drawn everything, helping
                // them meanwhile, unless more comes in.
                if busy && !self.pool_done() {
                    backoff.spin();
                    continue;
                }
                if busy {
                    busy = false;
                    self.busy.store(false, Release);
                    self.host.busy(false);
                }
                // Stays set across sleeps, so an idle engine wakes only for
                // the park backstop and goes straight back to sleep.
                if self.quit.load(Relaxed) {
                    return;
                }
                let since = *idle_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() < IDLE_SPIN {
                    backoff.spin();
                } else {
                    self.sleep();
                }
                continue;
            };
            idle_since = None;
            backoff.reset();
            if !busy {
                busy = true;
                self.busy.store(true, Release);
                self.host.busy(true);
            }
            self.tap(a, val);
            if a & WIDE != 0 {
                self.apply64(a & !WIDE, val);
            } else {
                self.write_reg(a, val as u32);
            }
            self.ib.consume();
        }
    }

    /// Park the engine's thread for up to 50 ms, unless a write came in
    /// before `asleep` was raised. The fence pairs with [`Self::wake`]'s.
    /// The timeout is only a backstop for a wake the fence protocol should
    /// never lose: long enough that an idle engine costs ~20 wakeups/s
    /// rather than 500.
    fn sleep(&self) {
        use std::sync::atomic::Ordering::*;
        self.asleep.store(true, Relaxed);
        std::sync::atomic::fence(SeqCst);
        if self.ib.is_empty() {
            std::thread::park_timeout(std::time::Duration::from_millis(50));
        }
        self.asleep.store(false, Relaxed);
    }

    /// How long a status read may wait for a busy engine: see
    /// [`RE_STATUS_POLL_WAIT`] and [`RE_STATUS_LOOP_WAIT`].
    fn status_wait(&self) -> std::time::Duration {
        if self.polled_busy.load(std::sync::atomic::Ordering::Relaxed) {
            RE_STATUS_LOOP_WAIT
        } else {
            RE_STATUS_POLL_WAIT
        }
    }

    /// After a write: unpark the engine's thread if it is asleep.
    fn wake(&self) {
        use std::sync::atomic::Ordering::*;
        std::sync::atomic::fence(SeqCst);
        if self.asleep.load(Relaxed) {
            if let Some(t) = self.engine.lock().unwrap().as_ref() {
                t.unpark();
            }
        }
    }

    /// The engine has carried out every write it was given. Whatever it
    /// was working on is in `ib` until it is done (the head moves after
    /// `busy` is raised), so an empty buffer with `busy` clear is idle.
    fn idle(&self) -> bool {
        self.ib.is_empty() && !self.busy.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Wait up to `limit` for the engine to finish what is queued: a
    /// snapshot of its registers means nothing with writes still in the
    /// interface buffer.
    pub fn drain(&self, limit: std::time::Duration) -> bool {
        let until = std::time::Instant::now() + limit;
        let backoff = crossbeam_utils::Backoff::new();
        while !self.idle() {
            if std::time::Instant::now() >= until {
                return false;
            }
            backoff.snooze();
        }
        true
    }

    /// Wait up to `limit` for the engine to carry out every MTE transfer
    /// queued so far.
    fn transfers_caught_up(&self, limit: std::time::Duration) -> bool {
        use std::sync::atomic::Ordering::Acquire;
        let caught_up = || self.transfers_done.load(Acquire) >= self.transfers_queued.load(Acquire);
        if caught_up() {
            return true;
        }
        let until = std::time::Instant::now() + limit;
        let backoff = crossbeam_utils::Backoff::new();
        while !caught_up() {
            if std::time::Instant::now() >= until {
                return false;
            }
            backoff.snooze();
        }
        true
    }

    /// Wait up to `limit` for the engine to be idle; whether it is.
    pub fn wait_idle_for(&self, limit: std::time::Duration) -> bool {
        self.drain(limit)
    }

    /// Wait until the engine is idle (tests and replays; the CPU retries).
    pub fn wait_idle(&self) {
        let backoff = crossbeam_utils::Backoff::new();
        while !self.idle() {
            backoff.snooze();
        }
    }

    /// The host's trace sees each entry as the engine takes it, with the
    /// registers it runs with: the entry's own value included, which a
    /// primitive's start needs decoded with it.
    #[inline(always)]
    fn tap(&self, a: u32, val: u64) {
        if !self.host.tapping() {
            return;
        }
        let (off, wide) = (a & !WIDE, a & WIDE != 0);
        self.host.tap(off, val, wide, &|| {
            let start = (off & 0xf000 == 0x2000 || off & 0xf000 == 0x3000) && off & 0x800 != 0;
            let base = if start { off & !0x800 } else { off };
            let mut r = self.regs.lock().unwrap().clone();
            let i = (base / 4) as usize;
            if i + 1 < r.len() {
                if wide {
                    r[i] = (val >> 32) as u32;
                    r[i + 1] = val as u32;
                } else {
                    r[i] = val as u32;
                }
            }
            r
        });
    }

    /// A CPU write of `width` (32 or 64) bits at register `off`, into the
    /// interface buffer. False while it is full: the CPU retries.
    pub fn write(&self, off: u32, val: u64, width: u8) -> bool {
        let pushed = self.ib.try_push(if width == 64 { off | WIDE } else { off }, val);
        self.host.ib_full(!pushed);
        if !pushed {
            return false;
        }
        self.host.ib_level(|| self.ib.len());
        if off & 0xf800 == 0x3800 {
            self.transfers_queued.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
        // Stored only when it changes: a store every write keeps the line
        // away from the engine's thread.
        if self.polled_busy.load(std::sync::atomic::Ordering::Relaxed) {
            self.polled_busy.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        self.wake();
        true
    }

    /// Primitives drawn so far.
    pub fn drawn(&self) -> u64 {
        self.drawn.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Triangles, lines and register-colour primitives drawn by the interpreter
    /// instead of a kernel: none when every one found a built-in or compiled kernel.
    pub fn interp_draws(&self) -> u64 {
        self.interp_draws.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Entries waiting in the interface buffer, and its depth.
    pub fn ib_len(&self) -> usize {
        self.ib.len()
    }

    pub const IB_DEPTH: usize = IB_DEPTH;

    /// Workers and bin size, when the engine draws on more than one thread.
    pub fn pool_info(&self) -> Option<(usize, u32)> {
        self.pool.get().map(|p| (p.workers, p.bin))
    }

    /// The registers, as the engine's thread last left them. Wait for
    /// [`Self::drain`] first for a state that means anything.
    pub fn regs_snapshot(&self) -> Vec<u32> {
        self.regs.lock().unwrap().clone()
    }

    /// Replace the registers (a snapshot load) and drop what was decoded from
    /// them. The engine must be idle.
    pub fn import_regs(&self, regs: &[u32]) {
        {
            let mut r = self.regs.lock().unwrap();
            let n = r.len().min(regs.len());
            r[..n].copy_from_slice(&regs[..n]);
        }
        self.tiles.invalidate();
        self.state_dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The state as plain words: version, registers, then the queued writes (offset with
    /// `WIDE` for 64 bits, value low, value high). The thread must be stopped or halted.
    pub fn export_state(&self) -> Result<Vec<u32>, StateError> {
        if self.started.load(std::sync::atomic::Ordering::Acquire) {
            return Err(StateError::Running);
        }
        let regs = self.regs.lock().unwrap();
        let queued = self.ib.pending_at(0);
        let mut w = Vec::with_capacity(3 + regs.len() + 3 * queued);
        w.push(STATE_VERSION);
        w.push(regs.len() as u32);
        w.extend_from_slice(&regs);
        w.push(queued as u32);
        for n in 0..queued {
            let (a, v) = self.ib.peek_nth_at(0, n).expect("a published entry");
            w.extend_from_slice(&[a, v as u32, (v >> 32) as u32]);
        }
        Ok(w)
    }

    /// Load words from [`Self::export_state`]; `start` carries out the queued writes. The
    /// thread must not be running. An error changes nothing.
    pub fn import_state(&self, words: &[u32]) -> Result<(), StateError> {
        if self.started.load(std::sync::atomic::Ordering::Acquire) {
            return Err(StateError::Running);
        }
        let bad = || StateError::Malformed;
        let [version, nregs, rest @ ..] = words else { return Err(bad()) };
        if *version != STATE_VERSION || *nregs as usize != RE_WORDS || rest.len() < RE_WORDS + 1 {
            return Err(bad());
        }
        let (regs, rest) = rest.split_at(RE_WORDS);
        let (queued, entries) = (rest[0] as usize, &rest[1..]);
        if queued >= IB_DEPTH || entries.len() != 3 * queued {
            return Err(bad());
        }
        self.clear_queue();
        *self.regs.lock().unwrap() = regs.to_vec();
        for e in entries.chunks_exact(3) {
            let ok = self.ib.try_push(e[0], e[1] as u64 | (e[2] as u64) << 32);
            debug_assert!(ok);
            if e[0] & 0xf800 == 0x3800 {
                self.transfers_queued.fetch_add(1, std::sync::atomic::Ordering::Release);
            }
        }
        self.tiles.invalidate();
        self.state_dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// Power-on registers and an empty queue; notes and counts stay. The thread must not be running.
    pub fn reset(&self) -> Result<(), StateError> {
        if self.started.load(std::sync::atomic::Ordering::Acquire) {
            return Err(StateError::Running);
        }
        self.clear_queue();
        *self.regs.lock().unwrap() = Self::initial_regs();
        self.tiles.invalidate();
        self.state_dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    fn initial_regs() -> Vec<u32> {
        // byteMask resets to all ones: NetBSD's MTE clears never write it.
        let mut regs = vec![0; RE_WORDS];
        regs[(MTE_BYTEMASK / 4) as usize] = 0xffff_ffff;
        regs
    }

    /// Drop the queued writes and the pacing counters that go with them.
    /// With the engine's thread not running, this thread is the buffer's consumer.
    fn clear_queue(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        while self.ib.peek().is_some() {
            self.ib.consume();
        }
        self.ib.flush_head();
        self.busy.store(false, Relaxed);
        self.polled_busy.store(false, Relaxed);
        self.transfers_queued.store(0, Relaxed);
        self.transfers_done.store(0, Relaxed);
    }

    /// Whether the engine has carried out every write it was given.
    pub fn is_idle(&self) -> bool {
        self.idle()
    }

    /// Render-state versions started (`state.rs`).
    pub fn state_versions(&self) -> u64 {
        self.state_versions.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// What the guest asked for that is not modelled, with counts (`re
    /// notes`).
    pub fn unhandled(&self) -> BTreeMap<String, u64> {
        let u = self.unhandled.lock().unwrap();
        u.list[..u.len].iter().map(|n| (String::from_utf8_lossy(&n.text[..n.text_len]).into_owned(), n.count)).collect()
    }

    /// Count something not modelled, printing it the first time. Nothing is
    /// allocated: the text is hashed as it is formatted and looked up in a
    /// fixed table, and kept only when it is new.
    fn note(&self, what: std::fmt::Arguments) {
        use std::fmt::Write;
        let mut h = NoteHash(0xcbf2_9ce4_8422_2325);
        let _ = h.write_fmt(what);
        let mut u = self.unhandled.lock().unwrap();
        let len = u.len;
        if let Some(n) = u.list[..len].iter_mut().find(|n| n.hash == h.0) {
            n.count += 1;
            return;
        }
        self.host.note(what);
        if u.len < NOTES {
            let i = u.len;
            u.len += 1;
            let n = &mut u.list[i];
            n.hash = h.0;
            n.count = 1;
            let mut t = NoteText { buf: &mut n.text, len: 0 };
            let _ = t.write_fmt(what);
            n.text_len = t.len;
        }
    }

    /// A CPU read: `None` (the CPU retries) for a register while the
    /// engine is busy. A status read waits a bounded time (100 us, then 20 ms
    /// in a polling loop) for a busy engine first, as iris's CPU needs.
    pub fn read_reg(&self, off: u32) -> Option<u32> {
        self.read_reg_waiting(off, true)
    }

    /// [`Self::read_reg`] without the waits: `None` at once while busy or an MTE transfer is
    /// outstanding (STATUS of a busy engine still answers, with its level).
    pub fn read_reg_nowait(&self, off: u32) -> Option<u32> {
        self.read_reg_waiting(off, false)
    }

    fn read_reg_waiting(&self, off: u32, wait: bool) -> Option<u32> {
        match off & !3 {
            // Busy: the four idle bits clear, and the interface buffer's
            // level as CRIME's own 64 entries would show it: what is
            // queued while that fits, one entry past it, so software that
            // waits for room (the kernel's MTE copies wait for 64 - level)
            // always finds some and the CPU runs ahead of the engine.
            //
            // That holds for primitives only: while an MTE transfer is
            // outstanding the read answers busy (the CPU retries) until it is
            // done. The O2's PROM clears memory with the MTE, reads this word
            // once and reuses that memory, which a late engine thread wiped. MTE
            // copies longer than 100 us lose their overlap with the CPU.
            // Primitives draw into main memory too, so software that reads
            // pixels back without an idle wait could race the same way. No
            // known guest does, and holding there would cost drawing overlap.
            STATUS | 0x4004 if !self.transfers_caught_up(if wait { RE_STATUS_POLL_WAIT } else { std::time::Duration::ZERO }) => None,
            STATUS | 0x4004 => Some(if self.idle() || (wait && self.drain(self.status_wait())) {
                self.polled_busy.store(false, std::sync::atomic::Ordering::Relaxed);
                RE_STATUS_IDLE
            } else {
                self.polled_busy.store(true, std::sync::atomic::Ordering::Relaxed);
                let n = self.ib.len();
                let shown = if n < IB_HW_DEPTH { n } else { 1 };
                (shown as u32) << RE_STATUS_IB_LEVEL_SHIFT
            }),
            // The spec has IntfBuf.ctl write-only, but IRIX reads it: bit 0
            // set raises the revision the kernel reports to the X server
            // (board info byte 0x29: CRIME ID's 1 plus this bit), which the
            // real O2 gives as 2. With 1 the X server takes an early chip's
            // path and cuts a window's clip list to the five screen masks
            // instead of using the clip-ID plane.
            IB_CONTROL => Some(1),
            0x0404 => Some(0),
            // Any other read waits for the engine to catch up, as a read
            // through CRIME's interface buffer would: drivers can use one as
            // a barrier before touching what the engine draws.
            _ if !self.idle() => None,
            o => Some(self.regs.lock().unwrap().get((o / 4) as usize).copied().unwrap_or(0)),
        }
    }

    /// A store to a tile TLB register drops the decoded tables
    /// (`pipe::tiles`). The spec applies TLB writes once the pipe has
    /// drained, and the engine's thread runs everything in order, so no
    /// primitive is drawing with the old ones.
    #[inline]
    fn tlb_written(&self, reg: u32) {
        if (0x1000..0x1700).contains(&reg) {
            self.tiles.invalidate();
        }
    }

    /// Word `reg` changed: a render-state word starts a new version
    /// (`state.rs`).
    #[inline]
    fn state_written(&self, reg: u32) {
        if (0x2000..0x2200).contains(&reg) && !tiles::GEOMETRY_WORD[((reg - 0x2000) / 4) as usize] {
            self.state_dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn write_reg(&self, off: u32, val: u32) {
        let page = off & 0xf000;
        let start = (page == 0x2000 || page == 0x3000) && off & 0x800 != 0;
        let reg = if start { off & !0x800 } else { off };
        {
            let mut r = self.regs.lock().unwrap();
            if let Some(slot) = r.get_mut((reg / 4) as usize) {
                if *slot != val {
                    *slot = val;
                    self.state_written(reg);
                }
            }
        }
        self.tlb_written(reg);
        if start {
            if page == 0x2000 {
                self.pixel_pipe();
            } else {
                self.transfer();
            }
        }
    }

}

impl<H: RamHost> Engine<H> {
    /// Both halves land before a start acts, so a 64-bit write to a start
    /// address (vertices 0 and 1 at once) draws with both.
    fn apply64(&self, a: u32, val: u64) {
        let page = a & 0xf000;
        let start = (page == 0x2000 || page == 0x3000) && a & 0x800 != 0;
        let base = if start { a & !0x800 } else { a };
        {
            let mut r = self.regs.lock().unwrap();
            for (k, v) in [(0, (val >> 32) as u32), (1, val as u32)] {
                if let Some(s) = r.get_mut((base / 4 + k) as usize) {
                    if *s != v {
                        *s = v;
                        self.state_written(base + 4 * k);
                    }
                }
            }
        }
        self.tlb_written(base);
        if start {
            if page == 0x2000 {
                self.pixel_pipe();
            } else {
                self.transfer();
            }
        }
    }
}

