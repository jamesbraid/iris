//! A RAM host over a heap buffer, in either layout, for the engine's own tests.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::ram::{DirtyRuns, Layout, Loc, Ram, RamHost, Run};

/// A zeroed block of `len` bytes that windows share, as the machine's RAM.
pub struct Mem {
    base: *mut u8,
    len: usize,
    generation: AtomicU64,
}

// SAFETY: the buffer lives as long as `Mem`; windows write it without a lock, as masters do.
unsafe impl Send for Mem {}
unsafe impl Sync for Mem {}

impl Mem {
    pub fn new(len: usize) -> Arc<Mem> {
        let buf = vec![0u8; len].into_boxed_slice();
        Arc::new(Mem { base: Box::into_raw(buf) as *mut u8, len, generation: AtomicU64::new(1) })
    }

    /// Change what `translate` answers, as a remap would.
    pub fn remap(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }
}

impl Drop for Mem {
    fn drop(&mut self) {
        // SAFETY: made by `Box::into_raw` of a boxed slice of this length.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.base, self.len)) });
    }
}

/// The host: a [`Mem`] whose bus address `a` is `Loc` `a`.
pub struct TestHost<const PLAIN: bool> {
    pub mem: Arc<Mem>,
    /// Runs published, in order.
    pub published: std::sync::Mutex<Vec<Run>>,
}

impl<const PLAIN: bool> TestHost<PLAIN> {
    pub fn new(len: usize) -> Self {
        TestHost { mem: Mem::new(len), published: Default::default() }
    }
}

/// What the engine's tests do with RAM, by address.
impl<const PLAIN: bool> TestHost<PLAIN> {
    /// `bytes` of RAM.
    pub fn single(bytes: usize) -> Self {
        Self::new(bytes)
    }

    /// RAM of the kits' sizes in MB together. (iris's O2Memory fits banks; here it is one block.)
    pub fn from_kits(kits: &[u32]) -> Result<Self, String> {
        Ok(Self::new(kits.iter().map(|&m| (m as usize) << 20).sum()))
    }

    /// Bank controls place iris's RAM; here memory is one block, so this does nothing.
    pub fn set_ctrl(&self, _bank: usize, _val: u64) {}

    /// A window of its own, as a worker has.
    pub fn window(&self) -> Window<PLAIN> {
        RamHost::window(self).unwrap()
    }

    pub fn write(&self, loc: usize, data: &[u8]) {
        self.window().write(loc, data);
    }

    pub fn bytes(&self, loc: usize, n: usize) -> Vec<u8> {
        let mut v = vec![0; n];
        self.window().read(loc, &mut v);
        v
    }

    pub fn get_be(&self, loc: usize, n: u32) -> u32 {
        self.window().get_be(loc, n)
    }

    pub fn len(&self) -> usize {
        self.mem.len
    }

    /// Where bus address `bus` is, if there is RAM there.
    pub fn dma_offset(&self, bus: u32) -> Option<usize> {
        self.window().translate(bus, 1)
    }

    /// `n` bytes from `loc` as the host keeps them: in a word-swapped host each word's bytes are reversed.
    pub fn raw(&self, loc: usize, n: usize) -> Vec<u8> {
        // SAFETY: a copy out of the buffer, which `n` is checked against.
        assert!(loc + n <= self.mem.len);
        unsafe { std::slice::from_raw_parts(self.mem.base.add(loc), n).to_vec() }
    }

    pub fn put_be(&self, loc: usize, n: u32, v: u32) {
        self.window().put_be(loc, n, v)
    }
}

impl<const PLAIN: bool> std::ops::Index<usize> for TestHost<PLAIN> {
    type Output = u8;
    fn index(&self, loc: usize) -> &u8 {
        assert!(loc < self.mem.len);
        // SAFETY: in the buffer, by the check.
        unsafe { &*self.mem.base.add(if PLAIN { loc } else { loc ^ 3 }) }
    }
}

impl<const PLAIN: bool> RamHost for TestHost<PLAIN> {
    type Window = Window<PLAIN>;

    fn window(&self) -> Option<Window<PLAIN>> {
        Some(Window { mem: self.mem.clone(), generation: 0, dirty: DirtyRuns::default(), tile: Cell::new((u64::MAX, 0)) })
    }

    fn publish(&self, runs: &[Run]) {
        self.published.lock().unwrap().extend_from_slice(runs);
    }
}

pub struct Window<const PLAIN: bool> {
    mem: Arc<Mem>,
    generation: u64,
    dirty: DirtyRuns,
    tile: Cell<(u64, usize)>,
}

impl<const PLAIN: bool> Window<PLAIN> {
    #[inline]
    fn at(&self, loc: Loc) -> *mut u8 {
        assert!(loc < self.mem.len, "test RAM access {loc:#x}");
        // SAFETY: in the buffer, by the check.
        unsafe { self.mem.base.add(if PLAIN { loc } else { loc ^ 3 }) }
    }
}

impl<const PLAIN: bool> Window<PLAIN> {
    pub fn bytes(&self, loc: Loc, n: usize) -> Vec<u8> {
        let mut v = vec![0; n];
        self.read(loc, &mut v);
        v
    }

    /// Where bus address `bus` is, if there is RAM there.
    pub fn translate_one(&self, bus: u32) -> Option<Loc> {
        self.translate(bus, 1)
    }
}

// SAFETY: `at` bounds-checks every access, the buffer outlives the window, and `Mem::remap` bumps the generation.
unsafe impl<const PLAIN: bool> Ram for Window<PLAIN> {
    const LAYOUT: Layout = if PLAIN { Layout::Plain } else { Layout::WordSwapped };

    fn begin(&mut self) {
        self.generation = self.mem.generation.load(Ordering::Acquire);
    }

    fn end(&mut self) {}

    fn generation(&self) -> u64 {
        self.generation
    }

    fn translate(&self, bus: u32, len: usize) -> Option<Loc> {
        (bus as usize + len.max(1) <= self.mem.len).then_some(bus as usize)
    }

    fn get_be(&self, loc: Loc, n: u32) -> u32 {
        (0..n as usize).fold(0, |v, k| v << 8 | self.byte(loc + k) as u32)
    }

    fn put_be(&mut self, loc: Loc, n: u32, v: u32) {
        let b = v.to_be_bytes();
        self.write(loc, &b[4 - n as usize..]);
    }

    fn byte(&self, loc: Loc) -> u8 {
        // SAFETY: `at` checked it.
        unsafe { *self.at(loc) }
    }

    fn read(&self, loc: Loc, out: &mut [u8]) {
        for (k, b) in out.iter_mut().enumerate() {
            *b = self.byte(loc + k);
        }
    }

    fn write(&mut self, loc: Loc, data: &[u8]) {
        for (k, &b) in data.iter().enumerate() {
            // SAFETY: `at` checked it.
            unsafe { *self.at(loc + k) = b };
        }
        self.dirty.add(loc, data.len());
    }

    fn write_span(&mut self, loc: Loc, len: usize, mut byte: impl FnMut(usize) -> Option<u8>) {
        for k in 0..len {
            if let Some(b) = byte(k) {
                // SAFETY: `at` checked it.
                unsafe { *self.at(loc + k) = b };
            }
        }
        self.dirty.add(loc, len);
    }

    fn fill_words_masked(&mut self, loc: Loc, words: usize, val: u32, mask: u32) {
        for i in 0..words {
            let old = self.get_be(loc + 4 * i, 4);
            self.put_be(loc + 4 * i, 4, (old & !mask) | (val & mask));
        }
    }

    fn base_ptr(&self) -> *mut u8 {
        self.mem.base
    }

    fn wrote(&mut self, loc: Loc, len: usize) {
        self.dirty.add(loc, len);
    }

    fn tile_cache(&self) -> &Cell<(u64, usize)> {
        &self.tile
    }

    fn runs_pending(&self) -> bool {
        !self.dirty.is_empty()
    }

    fn take_runs(&mut self, out: &mut Vec<Run>) {
        self.dirty.take(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ram::Draw;

    fn round_trip<const PLAIN: bool>() {
        let host = TestHost::<PLAIN>::new(0x10000);
        let mut w = RamHost::window(&host).unwrap();
        w.put_be(0x100, 4, 0x1122_3344);
        assert_eq!(w.get_be(0x100, 4), 0x1122_3344);
        assert_eq!(w.get_be(0x100, 2), 0x1122);
        assert_eq!(w.get_be(0x102, 2), 0x3344);
        assert_eq!([w.byte(0x100), w.byte(0x101), w.byte(0x102), w.byte(0x103)], [0x11, 0x22, 0x33, 0x44]);
        // The host's u32 at an aligned word is the big-endian value as it stands, or its swap.
        let host_word = unsafe { (w.base_ptr().add(0x100) as *const u32).read_unaligned() };
        assert_eq!(host_word, if PLAIN { 0x4433_2211 } else { 0x1122_3344 });
    }

    #[test]
    fn both_layouts_read_back_what_was_written() {
        round_trip::<false>();
        round_trip::<true>();
    }

    #[test]
    fn dirty_runs_are_coalesced_and_handed_back() {
        let host = TestHost::<true>::new(0x10000);
        let mut w = RamHost::window(&host).unwrap();
        {
            let mut d = Draw::new(&mut w);
            d.put_be(0x100, 4, 1);
            d.put_be(0x104, 4, 2);
            d.write(0x200, &[1, 2, 3]);
        }
        let mut runs = Vec::new();
        w.take_runs(&mut runs);
        assert_eq!(runs, [Run { loc: 0x100, len: 8 }, Run { loc: 0x200, len: 3 }]);
        w.take_runs(&mut runs);
        assert_eq!(runs.len(), 2, "taken once");
    }
}
