//! What a parked processor waits on.

/// Most words a park lists. A pass that touches more is refused.
pub(crate) const MAX_INPUTS: usize = 1024;

/// The 64-bit mask with 0xff in each byte lane `m` selects.
pub(crate) fn lanes(m: u8) -> u64 {
    (0..8)
        .filter(|i| m & (1 << i) != 0)
        .fold(0, |a, i| a | (0xff << (8 * i)))
}

/// An aligned 8-byte word of physical memory a park depends on. A store by anyone that
/// changes a byte in `mask` ends the park.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Input {
    /// Physical address, a multiple of 8.
    pub word: u64,
    /// What memory held: lane `i` (bits 8i..8i+8) is the byte at `word + i`.
    pub img: u64,
    /// The byte lanes the pass read.
    pub mask: u8,
}

impl Input {
    /// Does memory now hold something else? `now` is the 8 bytes at `word` as a
    /// little-endian `u64`, whatever the guest's byte order.
    pub fn differs(&self, now: u64) -> bool {
        (now ^ self.img) & lanes(self.mask) != 0
    }
}
