//! A colour of twelve bits a component, kept as the byte a component every 8-bit path reads and a second word.
//!
//! A buffer of a 12-bit window takes 48 bits a pixel (kona platforms/ir/framebuffer-depth-and-visuals.md, the
//! buffer sizes). How the board arranges them is unknown. Here the colour word keeps the value rounded to eight
//! bits, which the display uses as in any window. A word beside the record holds, in the same byte, the twelve bits
//! less those of the colour word's byte widened, at most `NEAR` either way. The X server widens a byte by repeating
//! its top four bits (kona platforms/ir/x-state-words.md, the colour words), so for what it writes that word is 0.

use super::ops::{pack_colour, LogicOp};

const MAX: u32 = 4095;
/// The most a value is from its rounded byte widened.
const NEAR: u32 = 9;

/// A byte as the twelve bits X widens it to.
#[inline(always)]
fn wide(byte: u32) -> u32 {
    byte << 4 | byte >> 4
}

/// `f` of each component, written out: the compiler leaves an array's `map` as calls in the fill loop.
#[inline(always)]
pub fn each<T: Copy, U>(c: [T; 4], f: impl Fn(T) -> U) -> [U; 4] {
    [f(c[0]), f(c[1]), f(c[2]), f(c[3])]
}

/// A component of thirteen bits as twelve, rounded to the nearest, and back. The tests hold both to the division.
#[inline(always)]
pub fn from13(c: u32) -> u32 {
    c >> 1
}

#[inline(always)]
pub fn to13(c: u32) -> u32 {
    c << 1 | c >> 11
}

/// A component of 0 to 1 as twelve bits, rounded.
pub fn from_unit(c: f32) -> u32 {
    (c.clamp(0.0, 1.0) * MAX as f32 + 0.5) as u32
}

pub fn to_unit(c: u32) -> f32 {
    c as f32 / MAX as f32
}

/// The second word of twelve-bit red, green, blue and alpha whose colour word `0xAARRGGBB` is `word`.
#[inline(always)]
pub fn rest(word: u32, [r, g, b, a]: [u32; 4]) -> u32 {
    let off = |v: u32, shift: u32| (v.wrapping_sub(wide(word >> shift & 0xff)) & 0xff) << shift;
    off(a, 24) | off(r, 16) | off(g, 8) | off(b, 0)
}

/// Both words of a colour of thirteen bits a component.
#[inline(always)]
pub fn split13(c: [u32; 4]) -> (u32, u32) {
    let word = pack_colour(c);
    (word, rest(word, each(c, from13)))
}

/// Both words of a colour of twelve bits a component.
pub fn split(c: [u32; 4]) -> (u32, u32) {
    split13(each(c, to13))
}

/// The red, green, blue and alpha of a pair of words.
#[inline(always)]
pub fn join(word: u32, low: u32) -> [u32; 4] {
    each([16, 8, 0, 24], |shift: u32| {
        let off = (low >> shift) as i8;
        (wide(word >> shift & 0xff) as i32 + off as i32).clamp(0, MAX as i32) as u32
    })
}

/// A second word as X may use it. X also draws in windows that keep eight bits, whose pixels can lie over what a
/// 12-bit window left there: a byte that no drawing leaves beside its own is dropped.
#[inline(always)]
pub fn known(low: u32) -> u32 {
    let kept = |shift: u32| if (low >> shift).wrapping_add(NEAR) & 0xff <= 2 * NEAR { low & 0xff << shift } else { 0 };
    kept(24) | kept(16) | kept(8) | kept(0)
}

/// What X leaves of the `old` pair of words when it writes the `source` pair under a logic operation and a mask of
/// planes, which the X server widens as it does a colour.
pub fn x_write(op: LogicOp, mask: u32, source: (u32, u32), old: (u32, u32)) -> (u32, u32) {
    let (s, d, m) = (join(source.0, known(source.1)), join(old.0, known(old.1)), join(mask, 0));
    split(each([0, 1, 2, 3], |k: usize| (op.apply(s[k], d[k]) & m[k] | d[k] & !m[k]) & MAX))
}

#[cfg(test)]
mod tests {
    use super::super::ops::{unpack_colour, FULL};
    use super::*;

    /// Every value comes back whole, thirteen bits hold it, and the colour word of a drawn colour is the one an
    /// 8-bit window has.
    #[test]
    fn a_twelve_bit_colour_survives_its_two_words() {
        for v in 0..=MAX {
            let c = [v, MAX - v, v ^ 0xa5, v / 3];
            let (word, low) = split(c);
            assert_eq!(join(word, low), c, "{v}");
            assert_eq!((to13(v), from13(to13(v))), ((v * FULL + MAX / 2) / MAX, v));
        }
        for c in 0..=FULL {
            let c = [c, FULL - c, c ^ 0x155, c / 3];
            let (word, low) = split13(c);
            assert_eq!((word, join(word, low)), (pack_colour(c), c.map(|c| (c * MAX + FULL / 2) / FULL)), "{c:?}");
        }
    }

    /// A byte a guest draws is the byte the screen shows. What X writes is its bytes with their top four bits
    /// repeated, and what it copies keeps its bytes whatever another window left beside them.
    #[test]
    fn a_byte_keeps_its_value_in_a_twelve_bit_window() {
        for b in 0..256u32 {
            let word = b * 0x0101_0101;
            assert_eq!(split13(unpack_colour(word)).0, word);
            for stale in 0..256u32 {
                let left = (word, stale * 0x0101_0101);
                let own = !(10..247).contains(&stale);
                assert_eq!(known(left.1), if own { left.1 } else { 0 });
                let xor = x_write(LogicOp::Xor, u32::MAX, (u32::MAX, 0), left).0;
                assert!((xor & 0xff).abs_diff(!b & 0xff) <= 1, "{b:#x} under {stale:#x}: {xor:#x}");
            }
        }
        assert_eq!(join(0xffff_ffff, 0), [MAX; 4]);
        assert_eq!(join(0x12ab_0080, 0), [0xaba, 0, 0x808, 0x121]);
    }

    /// The range `known` takes as a byte's own is what a drawn and a cleared colour leave.
    #[test]
    fn a_twelve_bit_value_is_near_its_byte() {
        let near = |word: u32, v: u32| assert!(wide(word & 0xff).abs_diff(v) <= NEAR, "{word:#x} {v:#x}");
        (0..=FULL).for_each(|c| near(pack_colour([c; 4]), from13(c)));
        (0..=1 << 20).map(|k| k as f32 / (1 << 20) as f32).for_each(|f| near((f * 255.0 + 0.5) as u32, from_unit(f)));
    }
}
