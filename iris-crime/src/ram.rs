//! Guest RAM as the rendering engine draws into it.
//!
//! The engine works on whatever memory implements [`Ram`]: the machine's
//! ([`crate::mem::O2Memory`], through iris-mem's window) or a plain buffer.
//! Each thread that draws opens a [`RamView`] and reaches it through
//! [`Mem`]. All of it resolves at compile time.

use std::cell::Cell;
use std::ops::{Deref, DerefMut, Index};

/// How a RAM keeps guest bytes in host memory.
pub trait ByteOrder: Copy + 'static {
    /// Whether byte `p` is at `base + p`; else it is at `base + (p ^ 3)`.
    const GUEST: bool;
}

/// Each word's bytes reversed: an aligned word is the guest's big-endian
/// value as a host u32.
#[derive(Clone, Copy)]
pub struct Swapped;

impl ByteOrder for Swapped {
    const GUEST: bool = false;
}

/// Bytes in the order the guest sees them.
#[derive(Clone, Copy)]
pub struct Guest;

impl ByteOrder for Guest {
    const GUEST: bool = true;
}

/// RAM the engine's threads each open a view of.
pub trait Ram: Send + Sync + 'static {
    type View: RamView;
    fn view(&self) -> Self::View;
}

/// One thread's view of RAM. An offset is whatever [`Self::dma_offset`]
/// makes of a bus address, as long as it keeps the address within a 64 KB
/// tile; the engine only adds to it.
///
/// # Safety
/// Memory comes in whole 4 KB pages: a byte is held with the rest of its page,
/// and written with the rest of its word.
/// Where [`Self::holds`] accepts `p` and `n` (64 KB at most), those bytes are
/// readable and writable until the next [`Self::begin`], while the [`Ram`]
/// the view came from lives, byte `p` where [`Self::Order`] puts it from
/// `base_ptr()`. Compiled kernels check nothing else.
pub unsafe trait RamView: Send + 'static {
    type Order: ByteOrder;

    fn base_ptr(&self) -> *mut u8;
    /// The offset bus address `addr` reaches, if there is memory there.
    fn dma_offset(&self, addr: u32) -> Option<usize>;
    /// Whether the `n` bytes from offset `p` are all memory.
    fn holds(&self, p: usize, n: usize) -> bool;

    /// A run of accesses starts: take the address decode as it stands.
    fn begin(&mut self) {}
    /// It ends: publish what [`Self::wrote`] was told.
    fn end(&mut self) {}
    /// `n` bytes from offset `p` were written.
    #[inline(always)]
    fn wrote(&mut self, _p: usize, _n: usize) {}
    /// Changes whenever [`Self::dma_offset`] could answer differently.
    #[inline(always)]
    fn decode_gen(&self) -> u64 {
        0
    }
}

/// A [`RamView`] as the engine uses it: big-endian accesses, checked
/// against what the view holds.
pub struct Mem<V: RamView> {
    v: V,
    /// The last tile looked up (`RegFile::tile_base`): (key, offset), keys
    /// built with [`RamView::decode_gen`] so a remap misses.
    pub(crate) tile: Cell<(u64, usize)>,
}

impl<V: RamView> Mem<V> {
    pub fn new(v: V) -> Self {
        Mem { v, tile: Cell::new((u64::MAX, 0)) }
    }

    /// Where bus address `addr` is, if all `n` bytes from there are memory.
    /// Every address the engine uses is decoded here.
    #[inline]
    pub(crate) fn dma_offset(&self, addr: u32, n: usize) -> Option<usize> {
        self.v.dma_offset(addr).filter(|&p| self.v.holds(p, n))
    }

    /// The host byte of offset `p`.
    ///
    /// # Safety
    /// The view holds `p`.
    #[inline(always)]
    unsafe fn at(&self, p: usize) -> *mut u8 {
        // SAFETY: the caller's.
        unsafe { self.v.base_ptr().add(if V::Order::GUEST { p } else { p ^ 3 }) }
    }

    /// The big-endian value of the `n`-byte item (1, 2 or 4) at `p`,
    /// aligned to `n`, in one host access.
    #[inline]
    pub(crate) fn get_be(&self, p: usize, n: u32) -> u32 {
        assert!(self.v.holds(p, 1) && p % n as usize == 0, "O2 memory read {p:#x}/{n}");
        let base = self.v.base_ptr();
        // SAFETY: the view holds the item's word.
        unsafe {
            match n {
                1 => *self.at(p) as u32,
                2 if V::Order::GUEST => u16::from_be((base.add(p) as *const u16).read_unaligned()) as u32,
                2 => (base.add(p ^ 2) as *const u16).read_unaligned() as u32,
                _ if V::Order::GUEST => u32::from_be((base.add(p) as *const u32).read_unaligned()),
                _ => (base.add(p) as *const u32).read_unaligned(),
            }
        }
    }

    /// Store the low `n` bytes of `v` (1, 2 or 4) at `p`, aligned to `n`,
    /// big-endian.
    #[inline]
    pub(crate) fn put_be(&mut self, p: usize, n: u32, v: u32) {
        assert!(self.v.holds(p, 1) && p % n as usize == 0, "O2 memory write {p:#x}/{n}");
        let base = self.v.base_ptr();
        // SAFETY: the view holds the item's word.
        unsafe {
            match n {
                1 => *self.at(p) = v as u8,
                2 if V::Order::GUEST => (base.add(p) as *mut u16).write_unaligned((v as u16).to_be()),
                2 => (base.add(p ^ 2) as *mut u16).write_unaligned(v as u16),
                _ if V::Order::GUEST => (base.add(p) as *mut u32).write_unaligned(v.to_be()),
                _ => (base.add(p) as *mut u32).write_unaligned(v),
            }
        }
        self.v.wrote(p, 1);
    }

    /// Write the bytes of `p..p + len` that `byte(k)` (k from 0) gives a
    /// value for, leaving the rest: the memory engine fills and copies
    /// spans a tile row at a time.
    #[inline]
    pub(crate) fn write_span(&mut self, p: usize, len: usize, mut byte: impl FnMut(usize) -> Option<u8>) {
        if len == 0 {
            return;
        }
        assert!(self.v.holds(p, len), "O2 memory span {p:#x}+{len:#x}");
        for k in 0..len {
            if let Some(b) = byte(k) {
                // SAFETY: the view holds the span.
                unsafe { *self.at(p + k) = b };
            }
        }
        self.v.wrote(p, len);
    }

    /// Store `val` through `mask` into `words` aligned 32-bit words from
    /// `p`: the memory engine's clears and fills.
    pub(crate) fn fill_words_masked(&mut self, p: usize, words: usize, val: u32, mask: u32) {
        if words == 0 {
            return;
        }
        assert!(p % 4 == 0 && self.v.holds(p, 4 * words), "O2 memory fill {p:#x}+{words} words");
        let (val, mask) = if V::Order::GUEST { (val.to_be(), mask.to_be()) } else { (val, mask) };
        for i in 0..words {
            // SAFETY: the view holds the words.
            unsafe {
                let q = self.v.base_ptr().add(p + 4 * i) as *mut u32;
                q.write_unaligned((q.read_unaligned() & !mask) | (val & mask));
            }
        }
        self.v.wrote(p, 4 * words);
    }
}

/// A byte, by offset.
impl<V: RamView> Index<usize> for Mem<V> {
    type Output = u8;
    #[inline]
    fn index(&self, p: usize) -> &u8 {
        assert!(self.v.holds(p, 1), "O2 memory read {p:#x}");
        // SAFETY: the view holds it.
        unsafe { &*self.at(p) }
    }
}

/// The view itself, for the runs and for compiled kernels.
impl<V: RamView> Deref for Mem<V> {
    type Target = V;
    fn deref(&self) -> &V {
        &self.v
    }
}

impl<V: RamView> DerefMut for Mem<V> {
    fn deref_mut(&mut self) -> &mut V {
        &mut self.v
    }
}

/// A view for one primitive: its run of accesses starts here and ends when
/// this is dropped.
pub struct Draw<'a, V: RamView>(&'a mut Mem<V>);

impl<'a, V: RamView> Draw<'a, V> {
    pub fn new(m: &'a mut Mem<V>) -> Self {
        m.begin();
        Draw(m)
    }
}

impl<V: RamView> Deref for Draw<'_, V> {
    type Target = Mem<V>;
    fn deref(&self) -> &Mem<V> {
        self.0
    }
}

impl<V: RamView> DerefMut for Draw<'_, V> {
    fn deref_mut(&mut self) -> &mut Mem<V> {
        self.0
    }
}

impl<V: RamView> Drop for Draw<'_, V> {
    fn drop(&mut self) {
        self.0.end();
    }
}
