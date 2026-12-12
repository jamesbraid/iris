//! What the engine needs of RAM: one window per thread that draws.

use std::cell::Cell;

/// A RAM identity, opaque to the engine: it only adds small offsets inside an extent
/// [`Ram::translate`] vouched for. (iris: guest physical address; QEMU: RAM region offset.)
pub type Loc = usize;

/// How host memory holds guest bytes. Compiled kernels are specialised on it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Layout {
    /// Byte `p` is at `base + (p ^ 3)`: an aligned word is a host `u32`
    /// holding the big-endian value as it stands.
    #[default]
    WordSwapped,
    /// Byte `p` is at `base + p`: a host `u32` read is little-endian.
    Plain,
}

/// Bytes `loc .. loc + len` were written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Run {
    pub loc: Loc,
    pub len: usize,
}

/// One thread's view of RAM, for runs of accesses. Values are big-endian as the guest sees them.
///
/// # Safety
/// `base_ptr() + loc` is valid for every extent `translate` vouched for in the current run,
/// `generation` changes whenever the mapping does, and the accessors bounds-check: kernels trust all three.
pub unsafe trait Ram: Send {
    const LAYOUT: Layout;

    /// Start a run: take the decode as it stands.
    fn begin(&mut self);
    /// End it. Writes since `begin` are published before this returns
    /// (iris) or recorded as coalesced runs for [`Ram::take_runs`] (QEMU).
    fn end(&mut self);

    /// Changes whenever a [`Ram::translate`] answer could.
    fn generation(&self) -> u64;
    /// `Some(loc)` only if all `len` bytes at CRIME bus address `bus` are
    /// writable board RAM, contiguous from `loc`. No side effects.
    fn translate(&self, bus: u32, len: usize) -> Option<Loc>;

    /// The `n`-byte item (1, 2 or 4) at `loc`, aligned to `n`.
    fn get_be(&self, loc: Loc, n: u32) -> u32;
    /// Store the low `n` bytes of `v` at `loc`, aligned to `n`.
    fn put_be(&mut self, loc: Loc, n: u32, v: u32);
    fn byte(&self, loc: Loc) -> u8;

    fn read(&self, loc: Loc, out: &mut [u8]);
    fn write(&mut self, loc: Loc, data: &[u8]);
    /// Write the bytes of `loc .. loc + len` that `byte(k)` gives a value
    /// for, leaving the rest.
    fn write_span(&mut self, loc: Loc, len: usize, byte: impl FnMut(usize) -> Option<u8>);
    /// Store `val` through `mask` into `words` aligned words from `loc`.
    fn fill_words_masked(&mut self, loc: Loc, words: usize, val: u32, mask: u32);

    /// For compiled kernels: `Self::LAYOUT` rules apply to `base + loc`. Valid within one
    /// RAM section for one run; the caller checked the extent with `translate`, reports writes with `wrote`.
    fn base_ptr(&self) -> *mut u8;
    fn wrote(&mut self, loc: Loc, len: usize);

    /// The engine's one-entry tile cache for this thread: (key, loc).
    fn tile_cache(&self) -> &Cell<(u64, usize)>;

    /// Whether `end` recorded runs that [`Ram::take_runs`] has not taken. A
    /// window that publishes at `end` has none.
    fn runs_pending(&self) -> bool {
        false
    }
    /// Move the runs recorded since the last call into `out`.
    fn take_runs(&mut self, _out: &mut Vec<Run>) {}
}

/// Where windows come from, and what the engine's threads tell the host.
///
/// Callbacks run on engine threads: they must not take a lock a thread calling `Engine::halt`
/// or `stop` may hold (QEMU's BQL). The host serialises `start`, `stop` and `halt`.
pub trait RamHost: Send + Sync + 'static {
    type Window: Ram;

    /// A window for the calling thread's use, or None if the board's RAM
    /// cannot be reached this way.
    fn window(&self) -> Option<Self::Window>;

    /// The first thing a worker or raster thread does, and the last.
    fn thread_enter(&self, _name: &str) {}
    fn thread_exit(&self) {}

    /// Make the writes `runs` visible to the rest of the machine; called by
    /// the shell through `Engine::publish`, where it likes.
    fn publish(&self, _runs: &[Run]) {}

    /// Something the guest asked for that is not modelled, the first time
    /// its text is seen.
    fn note(&self, _what: std::fmt::Arguments<'_>) {}

    /// Whether `tap` wants every interface buffer entry.
    fn tapping(&self) -> bool {
        false
    }
    /// An interface buffer entry as the engine takes it: register offset,
    /// value, whether it is 64 bits wide, and the registers as they stand.
    fn tap(&self, _off: u32, _val: u64, _wide: bool, _regs: &dyn Fn() -> Vec<u32>) {}

    /// Edges for a profiler: engine busy, interface buffer full, its level (only computed if asked for).
    fn busy(&self, _busy: bool) {}
    fn ib_full(&self, _full: bool) {}
    fn ib_level(&self, _len: impl FnOnce() -> usize) {}
    /// A primitive or transfer starts; dropping the answer ends it.
    fn scope(&self, _kind: Scope, _n: u64) -> Option<Box<dyn std::any::Any>> {
        None
    }
}

/// What a [`RamHost::scope`] covers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Primitive,
    Transfer,
}

/// A window for one primitive: the decode taken when it starts, the writes
/// published when it ends.
pub struct Draw<'a, R: Ram>(&'a mut R);

impl<'a, R: Ram> Draw<'a, R> {
    pub fn new(w: &'a mut R) -> Self {
        w.begin();
        Draw(w)
    }
}

impl<R: Ram> std::ops::Deref for Draw<'_, R> {
    type Target = R;
    fn deref(&self) -> &R {
        self.0
    }
}

impl<R: Ram> std::ops::DerefMut for Draw<'_, R> {
    fn deref_mut(&mut self) -> &mut R {
        self.0
    }
}

impl<R: Ram> Drop for Draw<'_, R> {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// Dirty runs coalesced as they are added, for a window that records them.
#[derive(Default)]
pub struct DirtyRuns(Vec<Run>);

impl DirtyRuns {
    /// Add `loc .. loc + len`, merged into the last run when they touch.
    #[inline]
    pub fn add(&mut self, loc: Loc, len: usize) {
        if len == 0 {
            return;
        }
        if let Some(last) = self.0.last_mut() {
            if loc <= last.loc + last.len && loc + len >= last.loc {
                let end = (last.loc + last.len).max(loc + len);
                last.loc = last.loc.min(loc);
                last.len = end - last.loc;
                return;
            }
        }
        self.0.push(Run { loc, len });
    }

    pub fn take(&mut self, out: &mut Vec<Run>) {
        out.append(&mut self.0);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
