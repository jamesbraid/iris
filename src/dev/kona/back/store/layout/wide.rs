//! A 12/12/12/12 RGBA colour buffer at 48 bits a pixel, in the colour words of a pixel's record.
//!
//! Established: 48 bits, so a buffer takes one and a half words (`layout` counts them). Inferred: the
//! colour words are one big-endian bit string, buffer `b` at bit 48 * b, red first. The fragment
//! conversion is approximated (nearest). X clients see 8 bits a component on these visuals while GL
//! sees 12 (established, reason unknown), so the X view is the top byte of each field.

use crate::dev::kona::back::store::{PixelStore, WordArray, POSITIONS};
use std::ops::Range;

/// Bits a buffer takes.
pub const BITS: usize = 48;

/// A component's largest 12-bit value and a fragment component's largest 13-bit value.
pub const MAX12: u32 = 4095;
pub const MAX13: u32 = 8191;

/// The colour words, counted from the first, that hold buffer `buffer`.
pub fn words(buffer: usize) -> Range<usize> {
    let start = BITS * buffer;
    start / 32..(start + BITS).div_ceil(32)
}

/// The first word a buffer starts in, the 64-bit window over it and the next word, and the shift of
/// the buffer's 48 bits in that window.
fn window(colour: &[u32], buffer: usize) -> (usize, u64, u32) {
    let (first, offset) = (BITS * buffer / 32, (BITS * buffer % 32) as u32);
    let pair = (colour[first] as u64) << 32 | colour.get(first + 1).copied().unwrap_or(0) as u64;
    (first, pair, 64 - BITS as u32 - offset)
}

/// Buffer `buffer`'s components, red first. The words must reach the buffer (`words(buffer).end`).
pub fn load(colour: &[u32], buffer: usize) -> [u16; 4] {
    let (_, pair, shift) = window(colour, buffer);
    unpack(pair >> shift)
}

/// Store `rgba` (12 bits each) as buffer `buffer`, leaving the other bits of its words alone.
pub fn store(colour: &mut [u32], buffer: usize, rgba: [u16; 4]) {
    let (first, pair, shift) = window(colour, buffer);
    let pair = pair & !(((1u64 << BITS) - 1) << shift) | pack(rgba) << shift;
    colour[first] = (pair >> 32) as u32;
    if let Some(next) = colour.get_mut(first + 1) {
        *next = pair as u32;
    }
}

/// Words of the string the four buffers of a window reach.
pub const SPAN: usize = 6;

/// A window's colour words resolved once for a job: word `k` of the string at `[k]`, None while
/// its array is unallocated (it reads zero).
pub type Arrays<'a> = [Option<WordArray<'a>>; SPAN];

/// The arrays of the window whose string starts at word position `base`.
pub fn resolve(store: &PixelStore, base: usize) -> Arrays<'_> {
    std::array::from_fn(|k| if base + k < POSITIONS { store.array(base + k) } else { None })
}

/// Buffer `buffer` (0 to 3) of the pixel at `index`.
///
/// # Safety
///
/// As `WordArray::load`: `index` is inside the arrays.
pub unsafe fn load_in(a: &Arrays<'_>, buffer: usize, index: usize) -> [u16; 4] {
    // SAFETY: the caller's.
    unsafe { Reader::new(a, buffer).at(index) }
}

/// `load_in` and `store_in` for many pixels of one buffer, looking its two arrays up once.
pub struct Reader<'a, 'b> {
    hi: Option<&'b WordArray<'a>>,
    lo: Option<&'b WordArray<'a>>,
    shift: u32,
}

impl<'a, 'b> Reader<'a, 'b> {
    pub fn new(a: &'b Arrays<'a>, buffer: usize) -> Self {
        debug_assert!(buffer < 4);
        let first = BITS * buffer / 32;
        Reader { hi: a[first].as_ref(), lo: a[first + 1].as_ref(), shift: 64 - BITS as u32 - (BITS * buffer % 32) as u32 }
    }

    /// Store `rgba` as the buffer at `index`; the rest of its two words stay. An absent array is not written.
    ///
    /// # Safety
    ///
    /// As `store_in`.
    #[inline(always)]
    pub unsafe fn put(&self, index: usize, rgba: [u16; 4]) {
        // SAFETY: the caller's.
        unsafe {
            let old = (self.hi.map_or(0, |a| a.load(index)) as u64) << 32 | self.lo.map_or(0, |a| a.load(index)) as u64;
            let new = old & !(((1u64 << BITS) - 1) << self.shift) | pack(rgba) << self.shift;
            if let Some(hi) = self.hi {
                hi.store(index, (new >> 32) as u32);
            }
            if let Some(lo) = self.lo {
                lo.store(index, new as u32);
            }
        }
    }

    /// The buffer's components at `index`.
    ///
    /// # Safety
    ///
    /// As `WordArray::load`: `index` is inside the arrays.
    #[inline(always)]
    pub unsafe fn at(&self, index: usize) -> [u16; 4] {
        // SAFETY: the caller's.
        let (hi, lo) = unsafe { (self.hi.map_or(0, |a| a.load(index)), self.lo.map_or(0, |a| a.load(index))) };
        unpack(((hi as u64) << 32 | lo as u64) >> self.shift)
    }
}

/// The four 12-bit components of a buffer's 48 bits, red first.
#[inline(always)]
fn unpack(value: u64) -> [u16; 4] {
    [(value >> 36 & MAX12 as u64) as u16, (value >> 24 & MAX12 as u64) as u16, (value >> 12 & MAX12 as u64) as u16, (value & MAX12 as u64) as u16]
}

/// The 48 bits of four 12-bit components, red first.
#[inline(always)]
fn pack(rgba: [u16; 4]) -> u64 {
    ((rgba[0] as u64 & MAX12 as u64) << 36) | ((rgba[1] as u64 & MAX12 as u64) << 24) | ((rgba[2] as u64 & MAX12 as u64) << 12) | (rgba[3] as u64 & MAX12 as u64)
}

/// Store `rgba` as buffer `buffer` (0 to 3) of the pixel at `index`, leaving the rest of its words.
///
/// # Safety
///
/// As `WordArray::store`; the arrays of `words(buffer)` are allocated (a draw's set-up does it).
pub unsafe fn store_in(a: &Arrays<'_>, buffer: usize, index: usize, rgba: [u16; 4]) {
    // SAFETY: the caller's.
    unsafe { Reader::new(a, buffer).put(index, rgba) }
}

/// `load_in` for one pixel, resolving the arrays of the string from word position `base`. An absent
/// array reads zero. `index` is row * pitch + column.
///
/// # Safety
///
/// As `load_in`.
pub unsafe fn load_at(store: &PixelStore, base: usize, buffer: usize, index: usize) -> [u16; 4] {
    // SAFETY: the caller's.
    unsafe { load_in(&resolve(store, base), buffer, index) }
}

/// `store_in` for one pixel; the caller has ensured the words `base + words(buffer)`.
///
/// # Safety
///
/// As `store_in`.
pub unsafe fn store_at(store: &PixelStore, base: usize, buffer: usize, index: usize, rgba: [u16; 4]) {
    // SAFETY: the caller's.
    unsafe { store_in(&resolve(store, base), buffer, index, rgba) }
}

/// A fragment's 13-bit component as a 12-bit one, rounded to nearest.
pub fn from_fragment(c: u32) -> u16 {
    ((c.min(MAX13) * MAX12 + MAX12) / MAX13) as u16
}

/// A 12-bit component as a fragment's 13-bit one, rounded to nearest.
pub fn to_fragment(c: u16) -> u32 {
    (c as u32 * MAX13 + MAX12 / 2) / MAX12
}

/// The X view of a component: its top eight bits.
pub fn narrow8(c: u16) -> u8 {
    (c >> 4) as u8
}

/// An 8-bit X component as 12 bits, `b << 4 | b >> 4` as the X server widens them.
pub fn widen8(b: u8) -> u16 {
    (b as u16) << 4 | (b as u16) >> 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffer_takes_one_and_a_half_words() {
        assert_eq!((words(0), words(1), words(2), words(3)), (0..2, 1..3, 3..5, 4..6));
    }

    /// Every 12-bit value comes back from each of four buffers, and a store leaves the others alone.
    #[test]
    fn twelve_bit_colour_round_trips_in_every_buffer() {
        let mut colour = [0xdead_beef_u32; 6];
        let neighbours = |c: &[u32; 6], b: usize| (0..4).filter(|&o| o != b).map(|o| load(c, o)).collect::<Vec<_>>();
        for b in 0..4 {
            let others = neighbours(&colour, b);
            for v in 0..=MAX12 as u16 {
                let rgba = [v, MAX12 as u16 - v, v ^ 0x555, v.rotate_left(3) & 0xfff];
                store(&mut colour, b, rgba);
                assert_eq!(load(&colour, b), rgba, "buffer {b} value {v}");
                assert_eq!(neighbours(&colour, b), others, "buffer {b} value {v}");
            }
        }
    }

    #[test]
    fn the_bit_string_runs_red_first_from_the_top_of_the_first_word() {
        let mut colour = [0u32; 3];
        store(&mut colour, 0, [0xabc, 0xdef, 0x123, 0x456]);
        store(&mut colour, 1, [0x789, 0xaaa, 0xbbb, 0xccc]);
        assert_eq!(colour, [0xabcd_ef12, 0x3456_789a, 0xaabb_bccc]);
        assert_eq!(load(&colour, 1), [0x789, 0xaaa, 0xbbb, 0xccc]);
    }

    #[test]
    fn a_fragment_component_round_trips_through_twelve_bits() {
        assert_eq!((from_fragment(0), from_fragment(MAX13), to_fragment(0), to_fragment(MAX12 as u16)), (0, 4095, 0, 8191));
        assert_eq!(from_fragment(u32::MAX), 4095);
        for v in 0..=MAX12 as u16 {
            assert_eq!(from_fragment(to_fragment(v)), v, "{v}");
        }
    }

    /// An X client's 8-bit component widens to 12 bits and narrows back to itself.
    #[test]
    fn the_x_view_is_the_top_byte() {
        assert_eq!((widen8(0), widen8(0xff), widen8(0x80)), (0, 0xfff, 0x808));
        for b in 0..=255u8 {
            assert_eq!(narrow8(widen8(b)), b);
        }
    }

    /// A pixel's buffers sit at `base`, a neighbour's words stay as they were, and an absent array reads zero.
    #[test]
    fn a_buffer_reads_and_writes_by_pixel_index() {
        let s = PixelStore::new(4, 2);
        // SAFETY (all loads and stores): the indices are inside the 4 x 2 arrays.
        assert_eq!(unsafe { load_at(&s, 3, 1, 5) }, [0; 4]);
        (3..9).for_each(|w| s.ensure(w));
        let (a, b) = ([0xabc, 0x123, 0xfed, 0x456], [0x111, 0x222, 0x333, 0x444]);
        unsafe {
            store_at(&s, 3, 0, 5, a);
            store_at(&s, 3, 1, 5, b);
        }
        assert_eq!(unsafe { (load_at(&s, 3, 0, 5), load_at(&s, 3, 1, 5)) }, (a, b));
        assert_eq!(s.read(1, 1, 3), 0xabc1_23fe, "the string starts at word position `base`");
        assert_eq!(unsafe { load_at(&s, 3, 1, 4) }, [0; 4]);
    }

    /// The pixel-indexed path agrees with the slice path in all four buffers.
    #[test]
    fn the_pixel_indexed_path_matches_the_slice_path_in_all_four_buffers() {
        let s = PixelStore::new(4, 2);
        (3..9).for_each(|w| s.ensure(w));
        let mut colour = [0x1234_5678_u32; 6];
        (0..6usize).for_each(|k| assert!(s.write(1, 1, 3 + k, colour[k])));
        for b in 0..4usize {
            let rgba = [0x100 * b as u16 + 0xa, 0x200 + b as u16, 0xfff - b as u16, 0x7f0 + b as u16];
            store(&mut colour, b, rgba);
            // SAFETY: inside the 4 x 2 arrays.
            unsafe { store_at(&s, 3, b, 5, rgba) };
            assert_eq!((0..6usize).map(|k| s.read(1, 1, 3 + k)).collect::<Vec<_>>(), colour.to_vec(), "words after buffer {b}");
        }
        for b in 0..4usize {
            assert_eq!(unsafe { load_at(&s, 3, b, 5) }, load(&colour, b), "buffer {b}");
        }
    }
}
