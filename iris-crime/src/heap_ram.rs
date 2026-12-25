//! A plain buffer as the rendering engine's RAM, for tests: no bus and no
//! mapped window.

use std::ops::Index;
use std::sync::Arc;

use crate::ram::{Ram, RamView};

/// `len` zeroed bytes.
#[derive(Clone)]
pub struct HeapRam {
    /// Words, so that aligned accesses are aligned in the host too.
    words: Arc<[std::sync::atomic::AtomicU32]>,
}

impl HeapRam {
    pub fn new(len: usize) -> Self {
        // SAFETY: a zeroed AtomicU32 is 0.
        HeapRam { words: unsafe { Arc::new_zeroed_slice(len / 4).assume_init() } }
    }

    pub fn len(&self) -> usize {
        4 * self.words.len()
    }

    fn host(&self, p: usize) -> *mut u8 {
        assert!(p < self.len(), "no memory at {p:#x}");
        // SAFETY: in the buffer.
        unsafe { (self.words.as_ptr() as *mut u8).add(p ^ 3) }
    }

    pub fn write(&self, p: usize, data: &[u8]) {
        for (k, &b) in data.iter().enumerate() {
            // SAFETY: `host` checked it.
            unsafe { *self.host(p + k) = b };
        }
    }

    pub fn bytes(&self, p: usize, n: usize) -> Vec<u8> {
        (p..p + n).map(|q| self[q]).collect()
    }

    pub fn get_be(&self, p: usize, n: u32) -> u32 {
        self.bytes(p, n as usize).iter().fold(0, |v, &b| v << 8 | b as u32)
    }

    pub fn put_be(&self, p: usize, n: u32, v: u32) {
        self.write(p, &v.to_be_bytes()[4 - n as usize..]);
    }

    pub fn dma_offset(&self, addr: u32) -> Option<usize> {
        self.view().dma_offset(addr)
    }
}

impl Index<usize> for HeapRam {
    type Output = u8;
    fn index(&self, p: usize) -> &u8 {
        // SAFETY: `host` checked it.
        unsafe { &*self.host(p) }
    }
}

impl Ram for HeapRam {
    type View = HeapRam;
    fn view(&self) -> HeapRam {
        self.clone()
    }
}

// SAFETY: `holds` checks the buffer's length, and the view keeps it alive.
unsafe impl RamView for HeapRam {
    #[inline(always)]
    fn base_ptr(&self) -> *mut u8 {
        self.words.as_ptr() as *mut u8
    }
    #[inline]
    fn dma_offset(&self, addr: u32) -> Option<usize> {
        // Memory answers from 0 and again from RAM_BASE.
        let p = (addr & (crate::addr::RAM_BASE - 1)) as usize;
        (addr < 2 * crate::addr::RAM_BASE && p < self.len()).then_some(p)
    }
    #[inline]
    fn holds(&self, p: usize, n: usize) -> bool {
        p.checked_add(n).is_some_and(|end| end <= self.len())
    }
}
