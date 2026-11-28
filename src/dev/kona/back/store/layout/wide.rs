//! A 12/12/12/12 RGBA colour buffer at 48 bits a pixel, in the colour words of a pixel's record.
//!
//! Established: 48 bits, so a buffer takes one and a half words (`layout` counts them). Inferred: the
//! colour words are one big-endian bit string, buffer `b` at bit 48 * b, red first. The fragment
//! conversion is approximated (nearest). X clients see 8 bits a component on these visuals while GL
//! sees 12 (established, reason unknown), so the X view is the top byte of each field.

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
    let value = pair >> shift;
    [36, 24, 12, 0].map(|at| (value >> at & MAX12 as u64) as u16)
}

/// Store `rgba` (12 bits each) as buffer `buffer`, leaving the other bits of its words alone.
pub fn store(colour: &mut [u32], buffer: usize, rgba: [u16; 4]) {
    let (first, pair, shift) = window(colour, buffer);
    let value = rgba.iter().fold(0u64, |v, &c| v << 12 | (c as u64 & MAX12 as u64));
    let pair = pair & !(((1u64 << BITS) - 1) << shift) | value << shift;
    colour[first] = (pair >> 32) as u32;
    if let Some(next) = colour.get_mut(first + 1) {
        *next = pair as u32;
    }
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
}
