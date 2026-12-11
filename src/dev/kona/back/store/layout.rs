//! Where a window's planes sit inside a pixel's words.
//!
//! The buffer-configuration command carries ten words and no raster manager
//! count: level, colour size, index size, double buffer, stereo, sample
//! count, depth bits, stencil bits, accumulation bits and auxiliary buffers.
//! From them the planes follow one another in a pixel's record in this order:
//! colour buffers, depth, 8-bit stencil, multisample colour, accumulation,
//! auxiliary (inferred, below). Sizes are in words; `S` is the sample count.
//! The layout is the same for 1, 2 and 4 raster managers.
//!
//! Grades. The order, the word counts per plane and the worked check below
//! are established from the pipe's firmware as software expectation; that the
//! counts are 32-bit words and that word 0 is the overlay level's colour word
//! are inferred. The unit of the window offset and what sets it beyond its
//! start-up value are unknown; here it is a plain word count that moves every
//! plane's base together.
//!
//! Three readings are the model's own, graded inferred. A sample count of 1
//! means multisampling is off, the same as 0 (the documents speak of "no
//! multisampling" and of `S` samples, and 1, 4 or 8 are the published
//! counts). A colour-index visual carries no colour size, so it reads as
//! under 12 bits and takes one word per buffer. An auxiliary buffer takes a
//! colour buffer's words after accumulation: the firmware lists the plane
//! there and gives it no size.
//!
//! What the hardware documents do not cover is refused with a reason, not
//! guessed: a depth width other than 16, 24 or 32 bits once rounded up to a
//! multiple of 8, a sample count other than 0, 1, 4 or 8, a stencil width
//! other than 0, 1 or 8, a colour size above 11 bits other than 12 or 16, a
//! level below 0, and an accumulation buffer on a 16-bit colour size (its
//! words depend on a firmware mode value nothing defines).

use crate::dev::kona::ident::Product;
use std::ops::Range;

pub mod wide;

/// The first colour word of a level-0 layout at window offset 0. The textport,
/// the X path, the GL path's draw target and the display's compose all use this
/// word and the one after it (the second buffer of a double-buffered window), so
/// that what is drawn is what is shown.
pub const MAIN_COLOUR_WORD: u32 = 1;

/// The ten words of the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferConfig {
    /// 0 for the main planes, above 0 an overlay.
    pub level: i32,
    /// Bits per colour component; 0 for a colour-index visual.
    pub colour_bits: u32,
    /// Bits of colour index; 0 for an RGB visual.
    pub index_bits: u32,
    pub double_buffer: bool,
    pub stereo: bool,
    pub samples: u32,
    pub depth_bits: u32,
    pub stencil_bits: u32,
    pub accum_bits: u32,
    pub aux: u32,
}

impl BufferConfig {
    pub const WORDS: usize = 10;

    pub fn from_words(w: &[u32; Self::WORDS]) -> BufferConfig {
        BufferConfig {
            level: w[0] as i32,
            colour_bits: w[1],
            index_bits: w[2],
            double_buffer: w[3] != 0,
            stereo: w[4] != 0,
            samples: w[5],
            depth_bits: w[6],
            stencil_bits: w[7],
            accum_bits: w[8],
            aux: w[9],
        }
    }
}

/// Why a configuration has no layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A level below 0.
    Underlay,
    /// A sample count other than 0, 1, 4 or 8.
    Samples,
    /// A depth width that rounds up to something other than 16, 24 or 32 bits.
    DepthWidth,
    /// A stencil width other than 0, 1 or 8.
    StencilWidth,
    /// An accumulation buffer on a 16-bit colour size.
    Accumulation16,
    /// A colour size of 13 to 15 bits, or above 16.
    ColourWidth,
    /// More words than the host's budget gives a pixel.
    OverBudget,
}

impl Refusal {
    pub const ALL: [Refusal; 7] = [
        Refusal::Underlay,
        Refusal::Samples,
        Refusal::DepthWidth,
        Refusal::StencilWidth,
        Refusal::Accumulation16,
        Refusal::ColourWidth,
        Refusal::OverBudget,
    ];
}

// The most words a pixel's record may take, from the host's own budget
// arithmetic.
//
// The host driver, not the board, picks a window's per-pixel class: it counts
// the managed area's pixels (the width rounded up to a multiple of 160, times
// the height), divides a budget of 32-bit words by that count and maps the
// quotient to a class of 64, 32, 16, 8 or 4 words. The budget is
// `rm_count * 5 * 2^22` words on an InfiniteReality. That the budget counts
// 32-bit words is inferred; the worked case agrees with it: one raster manager
// at 1280 x 1024 gives 20,971,520 words over 1,310,720 pixels, 16 words, the
// published 512 bits per pixel. The back end does not report a class (the guest
// derives it from the raster manager count and the managed size); the bound only
// limits the model: a layout that needs more words than it allows is refused.

/// The widths the host rounds the managed area's width up to.
const WIDTH_UNIT: u32 = 160;

/// The classes, in words per pixel, largest first.
const CLASSES: [u32; 5] = [64, 32, 16, 8, 4];

/// Budget words a raster manager adds: 5 * 2^22 on an InfiniteReality2 and 3, 5 * 2^27 on a 4
/// (software expectation, the driver's arithmetic; that they are 32-bit words is inferred).
pub const IR3_WORDS_PER_RM: u64 = 5 << 22;
pub const IR4_WORDS_PER_RM: u64 = 5 << 27;

/// How a board set's firmware turns raster managers and a managed area into words a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Budget {
    /// Managers times 5 * 2^22, over the pixels.
    Ir3,
    /// Managers times 2^23 over the pixels, in whole units, times 80. Divide-first is inferred from the
    /// product's per-manager constant alone; no source states the order.
    Ir4,
}

impl Budget {
    pub fn of(product: Product) -> Budget {
        match product {
            Product::Ir2 | Product::Ir2e | Product::Ir3 => Budget::Ir3,
            Product::Ir4 => Budget::Ir4,
        }
    }

    /// The words a pixel gets at the area, or `None` for an empty one.
    pub fn quotient(self, rm_count: u32, width: u32, height: u32) -> Option<u64> {
        let (pixels, rms) = (managed_pixels(width, height), rm_count as u64);
        (pixels != 0).then(|| match self {
            Budget::Ir3 => IR3_WORDS_PER_RM * rms / pixels,
            Budget::Ir4 => (rms * (IR4_WORDS_PER_RM / 80) / pixels) * 80,
        })
    }
}

/// The managed area's pixels as the host counts them.
fn managed_pixels(width: u32, height: u32) -> u64 {
    width.div_ceil(WIDTH_UNIT) as u64 * WIDTH_UNIT as u64 * height as u64
}

/// The words a pixel's record may take, or 0 when the budget gives less than the
/// smallest class (which the hardware documents do not cover).
pub fn record_words(budget: Budget, rm_count: u32, width: u32, height: u32) -> u32 {
    let quotient = budget.quotient(rm_count, width, height).unwrap_or(0);
    CLASSES.into_iter().find(|&c| quotient >= c as u64).unwrap_or(0)
}

/// The area as the loader allocates it: width up to a multiple of 160, height up to 8, with no
/// upper clamp (2048 x 1120 is 2080 x 1120). `None` for an empty side or one past its 16-bit field.
pub fn allocation(width: u32, height: u32) -> Option<(u32, u32)> {
    let (w, h) = (width.div_ceil(WIDTH_UNIT) * WIDTH_UNIT, height.div_ceil(8) * 8);
    (width != 0 && height != 0 && w <= u16::MAX as u32 && h <= u16::MAX as u32).then_some((w, h))
}

/// A pixel depth, code 0 to 3: 8, 16, 32 or 64 budget words a pixel (established).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Depth {
    Small,
    Medium,
    Large,
    ExtraLarge,
}

impl Depth {
    pub const ALL: [Depth; 4] = [Depth::Small, Depth::Medium, Depth::Large, Depth::ExtraLarge];

    pub fn code(self) -> u32 {
        self as u32
    }

    pub fn from_code(code: u32) -> Option<Depth> {
        Self::ALL.get(code as usize).copied()
    }

    /// The budget words a pixel needs at this depth.
    pub fn words(self) -> u64 {
        8 << self.code()
    }
}

/// The deepest depth `rm_count` managers hold at the area, or `None` when not
/// even Small fits. The host's resolver (log2 of this quotient, 3 to 7, to codes 0 to 3) names it
/// when a request names none.
pub fn depth_within(budget: Budget, rm_count: u32, width: u32, height: u32) -> Option<Depth> {
    let quotient = budget.quotient(rm_count, width, height)?;
    Depth::ALL.into_iter().rev().find(|d| quotient >= d.words())
}

/// The depth a frame-buffer set-up's depth word names, within what the budget holds. 0 to 3 name a
/// depth, which the set-up uses even when it does not fit (and raises the error flag: the `bool`).
/// -1 takes Medium when the budget holds it and Small otherwise; -2 and any other value take the
/// deepest that fits (inferred from the deskside capture: Medium at one and two managers at 1280x1024).
pub fn depth_for_word(budget: Budget, rm_count: u32, width: u32, height: u32, word: u32) -> Option<(Depth, bool)> {
    let deepest = depth_within(budget, rm_count, width, height)?;
    Some(match Depth::from_code(word) {
        Some(named) => (named, named > deepest),
        None if word == u32::MAX => (deepest.min(Depth::Medium), false),
        None => (deepest, false),
    })
}

/// A window's planes as word ranges in a pixel's record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub colour: Range<u32>,
    pub depth: Range<u32>,
    pub stencil: Range<u32>,
    pub multisample: Range<u32>,
    pub accumulation: Range<u32>,
    /// The last word the window uses.
    pub last: u32,
    /// A 12-bit colour window at level 0: its colour words are a 48-bit string per buffer, which
    /// the display cannot tell from its tables.
    pub wide: bool,
}

impl Layout {
    /// Words a pixel's record needs, counting word 0.
    pub fn words(&self) -> u32 {
        self.last + 1
    }

    /// The layout of `cfg` for a window at `window_offset` words, or why not.
    /// `bound` is the most words a pixel may take (`record_words`):
    /// a layout needing more is refused.
    pub fn new(cfg: &BufferConfig, window_offset: u32, bound: u32) -> Result<Layout, Refusal> {
        if cfg.level < 0 {
            return Err(Refusal::Underlay);
        }
        if cfg.colour_bits >= 12 && !matches!(cfg.colour_bits, 12 | 16) {
            return Err(Refusal::ColourWidth);
        }
        let s = cfg.samples;
        if !matches!(s, 0 | 1 | 4 | 8) {
            return Err(Refusal::Samples);
        }
        let multisampled = s > 1;
        let depth = if cfg.depth_bits == 0 { 0 } else { cfg.depth_bits.div_ceil(8) * 8 };
        if !matches!(depth, 0 | 16 | 24 | 32) {
            return Err(Refusal::DepthWidth);
        }
        if !matches!(cfg.stencil_bits, 0 | 1 | 8) {
            return Err(Refusal::StencilWidth);
        }

        // Colour: one word per buffer under 12 bits or at exactly 16, one and a
        // half, rounded up, at 12 (other sizes are refused above). Index
        // visuals carry no component size and so take one word.
        let buffers = 1 + cfg.double_buffer as u32 + 2 * cfg.stereo as u32;
        let wide = cfg.colour_bits == 12;
        let colour_words = if wide { (buffers * 3).div_ceil(2) } else { buffers };
        let colour_start = if cfg.level == 0 { window_offset + MAIN_COLOUR_WORD } else { 0 };
        let colour = colour_start..colour_start + colour_words;

        // Depth: none without depth; one word without multisampling; with it
        // S/2 for 16 bits and 3S/4 for 24 or 32. A 1-bit stencil with no depth
        // takes one word.
        let depth_words = match (depth, multisampled) {
            (0, _) => (cfg.stencil_bits == 1) as u32,
            (_, false) => 1,
            (16, true) => s / 2,
            (_, true) => 3 * s / 4,
        };
        let depth_range = colour.end..colour.end + depth_words;

        // 8-bit stencil: max(1, S/4) words. A 1-bit stencil shares the depth word.
        let stencil_words = if cfg.stencil_bits == 8 { (s / 4).max(1) } else { 0 };
        let stencil = depth_range.end..depth_range.end + stencil_words;

        // Multisample colour: 3S/4 words under 12 bits or at 16, 3S/2 at 12.
        let ms_words = match (multisampled, wide) {
            (false, _) => 0,
            (true, false) => 3 * s / 4,
            (true, true) => 3 * s / 2,
        };
        let multisample = stencil.end..stencil.end + ms_words;

        // Accumulation: none without, none in colour-index mode; else 3 words
        // under 12 bits, 4 at 12; 16 bits is 2 or 4 by a mode the hardware documents do
        // not define.
        let accum_words = if cfg.accum_bits == 0 || cfg.index_bits != 0 {
            0
        } else if cfg.colour_bits == 16 {
            return Err(Refusal::Accumulation16);
        } else if cfg.colour_bits < 12 {
            3
        } else {
            4
        };
        let accumulation = multisample.end..multisample.end + accum_words;

        // Auxiliary buffers follow accumulation, each a colour buffer's words (approximated: no size is
        // known). They count against the budget; saturating, as the count is the guest's.
        let aux_words = if wide { cfg.aux.saturating_mul(3).div_ceil(2) } else { cfg.aux };
        let last = accumulation.end.saturating_add(aux_words) - 1;
        let layout = Layout { colour, depth: depth_range, stencil, multisample, accumulation, last, wide: wide && cfg.level == 0 };
        if layout.words() > bound {
            return Err(Refusal::OverBudget);
        }
        Ok(layout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worked case: one raster manager, 1280 x 1024, 16 words, 512 bits.
    #[test]
    fn one_raster_manager_at_1280_by_1024_is_sixteen_words() {
        assert_eq!(IR3_WORDS_PER_RM, 20_971_520);
        assert_eq!(managed_pixels(1280, 1024), 1_310_720);
        assert_eq!(record_words(Budget::Ir3, 1, 1280, 1024), 16);
        assert_eq!(record_words(Budget::Ir3, 2, 1280, 1024), 32);
        assert_eq!(record_words(Budget::Ir3, 4, 1280, 1024), 64);
    }

    /// The width rounds up to a multiple of 160 before the division, and a
    /// quotient between two classes falls to the smaller.
    #[test]
    fn the_width_rounds_up_and_a_quotient_takes_the_lower_class() {
        assert_eq!(managed_pixels(1, 1), 160);
        assert_eq!(managed_pixels(161, 1), 320);
        assert_eq!(managed_pixels(1920, 1080), 1920 * 1080);
        assert_eq!(managed_pixels(1921, 1080), 2080 * 1080);
        // 2048 rounds up to 2080: 20,971,520 / 4,259,840 = 4.9, the 4-word class.
        assert_eq!(record_words(Budget::Ir3, 1, 2048, 2048), 4);
        // 1920 x 1200: 20,971,520 / 2,304,000 = 9, so the 8-word class.
        assert_eq!(record_words(Budget::Ir3, 1, 1920, 1200), 8);
        assert_eq!(record_words(Budget::Ir3, 1, 0, 1024), 0);
    }

    #[test]
    fn the_loader_rounds_the_width_to_160_and_the_height_to_8() {
        assert_eq!(allocation(1280, 1024), Some((1280, 1024)));
        assert_eq!(allocation(2048, 1120), Some((2080, 1120)));
        assert_eq!(allocation(1921, 1081), Some((2080, 1088)));
        assert_eq!(allocation(0, 8), None);
        assert_eq!(allocation(8, 0), None);
        assert_eq!(allocation(65_440, 8), Some((65_440, 8)));
        assert_eq!(allocation(65_441, 8), None, "the rounded width is a 16-bit field");
        assert_eq!(allocation(160, 65_529), None);
    }

    /// The budget over the 160-rounded pixel count, against thresholds 8, 16, 32 and 64.
    #[test]
    fn the_budget_chooses_the_depth_by_area_and_raster_managers() {
        use Depth::*;
        let at = |b, w, h| [1, 2, 4].map(|rms| depth_within(b, rms, w, h));
        assert_eq!(Budget::of(Product::Ir3), Budget::Ir3);
        assert_eq!(at(Budget::Ir3, 1280, 1024), [Some(Medium), Some(Large), Some(ExtraLarge)]);
        assert_eq!(at(Budget::Ir3, 1920, 1200), [Some(Small), Some(Medium), Some(Large)]);
        assert_eq!(at(Budget::Ir3, 2048, 1120), [Some(Small), Some(Medium), Some(Large)], "2080 x 1120 counted");
        assert_eq!(at(Budget::Ir4, 1280, 1024), [Some(ExtraLarge); 3]);
        assert_eq!(at(Budget::Ir4, 1920, 1200), [Some(ExtraLarge); 3]);
        assert_eq!(at(Budget::Ir4, 2048, 1120), [Some(ExtraLarge); 3]);
        assert_eq!(depth_within(Budget::Ir3, 1, 4096, 4096), None, "under 8 words a pixel");
        assert_eq!(depth_within(Budget::Ir3, 1, 0, 1024), None);
    }

    /// The IR4's firmware divides before it multiplies by 80, so its quotient moves in steps of 80.
    #[test]
    fn the_ir4_budget_steps_by_eighty_words() {
        assert_eq!(Budget::Ir4.quotient(1, 1280, 1024), Some(6 * 80));
        assert_eq!(Budget::Ir4.quotient(1, 4096, 4096), Some(0), "less than one unit a pixel");
        assert_eq!(depth_within(Budget::Ir4, 1, 4096, 4096), None);
        assert_eq!(depth_within(Budget::Ir4, 4, 4096, 4096), Some(Depth::ExtraLarge));
    }

    /// Word -1 takes Medium or Small, -2 and the rest the deepest that fits, and a named depth the
    /// budget cannot hold is flagged.
    #[test]
    fn the_depth_word_names_a_depth_or_asks_the_budget() {
        use Depth::*;
        let word = |rms, w, h, d| depth_for_word(Budget::Ir3, rms, w, h, d);
        let m1 = u32::MAX;
        assert_eq!(word(1, 1280, 1024, m1), Some((Medium, false)), "16 words a pixel is Medium");
        assert_eq!(word(2, 1280, 1024, m1), Some((Medium, false)), "-1 never goes past Medium");
        assert_eq!(word(4, 1280, 1024, m1), Some((Medium, false)));
        assert_eq!(word(1, 1920, 1200, m1), Some((Small, false)), "9 words: Small");
        assert_eq!(word(2, 1280, 1024, m1 - 1), Some((Large, false)), "-2 takes the deepest");
        assert_eq!(word(2, 1280, 1024, 99), Some((Large, false)), "any other value too");
        assert_eq!(word(2, 1280, 1024, 3), Some((ExtraLarge, true)), "named deeper than 32 words");
        assert_eq!(word(1, 1280, 1024, 0), Some((Small, false)), "a shallower named depth is allowed");
        assert_eq!(word(1, 4096, 4096, m1), None);
    }

    #[test]
    fn a_depth_is_its_code_and_its_words() {
        assert_eq!(Depth::ALL.map(|d| (d.code(), d.words())), [(0, 8), (1, 16), (2, 32), (3, 64)]);
        assert_eq!(Depth::from_code(3), Some(Depth::ExtraLarge));
        assert_eq!(Depth::from_code(4), None);
        assert_eq!(Depth::from_code(u32::MAX), None);
    }

    fn cfg(w: [u32; 10]) -> BufferConfig {
        BufferConfig::from_words(&w)
    }

    /// The hardware document's consistency check: an RGB10 double-buffered pixel with 4
    /// samples, 24 bits of depth, 8 of stencil and accumulation takes colour 2
    /// words (1 and 2), depth 3, stencil 1, multisample colour 3 and
    /// accumulation 3, and ends at word 12: 13 words counting word 0.
    #[test]
    fn the_worked_check_ends_at_word_12() {
        let l = Layout::new(&cfg([0, 10, 0, 1, 0, 4, 24, 8, 25, 0]), 0, 16).unwrap();
        assert_eq!(l.colour, 1..3);
        assert_eq!(l.depth, 3..6);
        assert_eq!(l.stencil, 6..7);
        assert_eq!(l.multisample, 7..10);
        assert_eq!(l.accumulation, 10..13);
        assert_eq!(l.last, 12);
        assert_eq!(l.words(), 13);
    }

    /// Colour: one word per buffer under 12 bits and at 16, one and a half
    /// (rounded up) otherwise; buffers are 1, 2, 3 or 4.
    #[test]
    fn colour_words_follow_the_size_and_the_buffer_count() {
        let words = |rgb, double, stereo| Layout::new(&cfg([0, rgb, 0, double, stereo, 0, 0, 0, 0, 0]), 0, 64).unwrap().colour.len();
        assert_eq!([words(8, 0, 0), words(8, 1, 0), words(8, 0, 1), words(8, 1, 1)], [1, 2, 3, 4]);
        assert_eq!([words(16, 0, 0), words(16, 1, 1)], [1, 4]);
        assert_eq!([words(12, 0, 0), words(12, 1, 0), words(12, 0, 1), words(12, 1, 1)], [2, 3, 5, 6]);
        assert_eq!(words(0, 0, 0), 1, "an index visual takes one word a buffer");
    }

    /// A visual of the kind a posted capture gives: 12-bit colour, double
    /// buffered, 23 bits of depth (24 once rounded), 1-bit stencil.
    #[test]
    fn a_one_bit_stencil_shares_the_depth_word() {
        let l = Layout::new(&cfg([0, 12, 0, 1, 0, 0, 23, 1, 0, 0]), 0, 16).unwrap();
        assert_eq!((l.colour.clone(), l.depth.clone(), l.stencil.clone()), (1..4, 4..5, 5..5));
        assert_eq!(l.words(), 5);
        // With no depth, the 1-bit stencil takes the word.
        let l = Layout::new(&cfg([0, 8, 0, 0, 0, 0, 0, 1, 0, 0]), 0, 16).unwrap();
        assert_eq!((l.colour.clone(), l.depth.clone()), (1..2, 2..3));
    }

    /// The 12-bit double-buffered visual with 32-bit depth, 8-bit stencil and accumulation is the
    /// one wide layout the model draws; 8-bit and 16-bit layouts are not wide.
    #[test]
    fn a_twelve_bit_layout_is_wide() {
        let l = Layout::new(&cfg([0, 12, 0, 1, 0, 0, 32, 8, 32, 0]), 0, 16).unwrap();
        assert_eq!((l.colour.len(), l.accumulation.len(), l.words(), l.wide), (3, 4, 10, true));
        for colour_bits in [0, 8, 16] {
            assert!(!Layout::new(&cfg([0, colour_bits, 0, 1, 0, 0, 24, 0, 0, 0]), 0, 16).unwrap().wide, "{colour_bits} bits");
        }
        assert!(!Layout::new(&cfg([1, 12, 0, 0, 0, 0, 0, 0, 0, 0]), 0, 16).unwrap().wide, "an overlay is never wide");
    }

    #[test]
    fn multisample_words_follow_the_sample_count() {
        let l4 = Layout::new(&cfg([0, 8, 0, 0, 0, 4, 16, 8, 0, 0]), 0, 64).unwrap();
        assert_eq!((l4.depth.len(), l4.stencil.len(), l4.multisample.len()), (2, 1, 3));
        let l8 = Layout::new(&cfg([0, 8, 0, 0, 0, 8, 24, 8, 0, 0]), 0, 64).unwrap();
        assert_eq!((l8.depth.len(), l8.stencil.len(), l8.multisample.len()), (6, 2, 6));
        let l12 = Layout::new(&cfg([0, 12, 0, 0, 0, 4, 24, 0, 0, 0]), 0, 64).unwrap();
        assert_eq!(l12.multisample.len(), 6);
    }

    /// Accumulation: 3 words under 12 bits, 4 at 12, none in index mode.
    #[test]
    fn accumulation_words_follow_the_colour_size() {
        let acc = |rgb, index| Layout::new(&cfg([0, rgb, index, 0, 0, 0, 0, 0, 25, 0]), 0, 64).unwrap().accumulation.len();
        assert_eq!([acc(8, 0), acc(12, 0), acc(0, 8)], [3, 4, 0]);
    }

    /// The 12-bit RGBA visuals of the decoded visual tables, by the depth that first offers them:
    /// Small only single-buffered, Medium the double-buffered one with accumulation and stencil, and the
    /// stereo variants from Medium (established).
    #[test]
    fn the_twelve_bit_visuals_first_fit_the_depths_the_tables_name() {
        let fits = |c: [u32; 10], depth: Depth| Layout::new(&cfg(c), 0, depth.words() as u32).is_ok();
        let single = [0, 12, 0, 0, 0, 0, 31, 1, 32, 0];
        let double = [0, 12, 0, 1, 0, 0, 32, 8, 32, 0];
        let stereo = [0, 12, 0, 1, 1, 0, 32, 8, 32, 0];
        assert_eq!(Layout::new(&cfg(single), 0, 8).unwrap().words(), 8);
        assert_eq!(Layout::new(&cfg(double), 0, 16).unwrap().words(), 10);
        assert_eq!(Layout::new(&cfg(stereo), 0, 16).unwrap().words(), 13);
        for (c, first) in [(single, Depth::Small), (double, Depth::Medium), (stereo, Depth::Medium)] {
            assert_eq!(Depth::ALL.map(|d| fits(c, d)), Depth::ALL.map(|d| d >= first), "{c:?}");
        }
        assert_eq!(Layout::new(&cfg(double), 0, 8), Err(Refusal::OverBudget));
    }

    /// An eight-sample 12-bit window with 24-bit depth, stencil and accumulation takes 28 words: Large
    /// and Extra-Large hold it, Medium does not.
    #[test]
    fn large_and_extra_large_hold_what_medium_cannot() {
        let c = cfg([0, 12, 0, 1, 0, 8, 24, 8, 32, 0]);
        let l = Layout::new(&c, 0, Depth::Large.words() as u32).unwrap();
        assert_eq!((l.colour.len(), l.depth.len(), l.stencil.len(), l.multisample.len(), l.accumulation.len(), l.words()), (3, 6, 2, 12, 4, 28));
        assert!(Layout::new(&c, 0, Depth::ExtraLarge.words() as u32).is_ok());
        assert_eq!(Layout::new(&c, 0, Depth::Medium.words() as u32), Err(Refusal::OverBudget));
    }

    /// The window offset moves every plane's base together; above level 0 the
    /// colour planes start at word 0.
    #[test]
    fn the_window_offset_moves_the_planes_together() {
        let c = cfg([0, 8, 0, 1, 0, 0, 24, 8, 0, 0]);
        let a = Layout::new(&c, 0, 64).unwrap();
        let b = Layout::new(&c, 5, 64).unwrap();
        assert_eq!(b.colour.start, a.colour.start + 5);
        assert_eq!((b.depth.start, b.stencil.start, b.last), (a.depth.start + 5, a.stencil.start + 5, a.last + 5));
        let overlay = Layout::new(&cfg([1, 0, 8, 0, 0, 0, 0, 0, 0, 0]), 0, 64).unwrap();
        assert_eq!(overlay.colour, 0..1);
        assert_eq!(overlay.words(), 1);
    }

    #[test]
    fn what_the_documents_do_not_cover_is_refused() {
        let r = |w: [u32; 10]| Layout::new(&cfg(w), 0, 64).unwrap_err();
        assert_eq!(r([u32::MAX, 8, 0, 0, 0, 0, 0, 0, 0, 0]), Refusal::Underlay);
        assert_eq!(r([0, 8, 0, 0, 0, 2, 0, 0, 0, 0]), Refusal::Samples);
        assert_eq!(r([0, 8, 0, 0, 0, 0, 8, 0, 0, 0]), Refusal::DepthWidth);
        assert_eq!(r([0, 8, 0, 0, 0, 0, 0, 4, 0, 0]), Refusal::StencilWidth);
        assert_eq!(r([0, 16, 0, 0, 0, 0, 0, 0, 25, 0]), Refusal::Accumulation16);
        for bits in [13, 15, 17, 32] {
            assert_eq!(r([0, bits, 0, 0, 0, 0, 0, 0, 0, 0]), Refusal::ColourWidth, "{bits}");
        }
    }

    /// An auxiliary buffer takes the words of one more colour buffer after accumulation (an
    /// approximation), so it counts against the budget but moves no other plane.
    #[test]
    fn an_auxiliary_buffer_reserves_colour_sized_words_after_accumulation() {
        let plain = Layout::new(&cfg([0, 12, 0, 1, 0, 0, 32, 8, 32, 0]), 0, 16).unwrap();
        let aux = Layout::new(&cfg([0, 12, 0, 1, 0, 0, 32, 8, 32, 1]), 0, 16).unwrap();
        assert_eq!((aux.colour.clone(), aux.accumulation.clone()), (plain.colour.clone(), plain.accumulation.clone()));
        assert_eq!((plain.words(), aux.words()), (10, 12), "one 12-bit buffer is a word and a half, rounded up");
        let narrow = Layout::new(&cfg([0, 8, 0, 1, 0, 0, 24, 0, 0, 2]), 0, 16).unwrap();
        assert_eq!(narrow.words(), 1 + 2 + 1 + 2);
        assert_eq!(Layout::new(&cfg([0, 8, 0, 0, 0, 0, 0, 0, 0, 16]), 0, 16), Err(Refusal::OverBudget));
        for (aux, colour) in [0x8000_0000, 0xffff_ffff, 1132192384].into_iter().flat_map(|a| [(a, 8), (a, 12)]) {
            assert_eq!(Layout::new(&cfg([0, colour, 0, 1, 0, 0, 32, 8, 0, aux]), 0, 16), Err(Refusal::OverBudget), "{aux:#x} at {colour} bits");
        }
    }

    /// The host's budget bounds the record: the worked check needs 13 words,
    /// which the 16-word class holds and the 8-word class does not.
    #[test]
    fn a_layout_over_the_budget_is_refused() {
        let c = cfg([0, 10, 0, 1, 0, 4, 24, 8, 25, 0]);
        assert!(Layout::new(&c, 0, 16).is_ok());
        assert_eq!(Layout::new(&c, 0, 12), Err(Refusal::OverBudget));
        assert_eq!(Layout::new(&c, 0, 0), Err(Refusal::OverBudget));
    }
}
