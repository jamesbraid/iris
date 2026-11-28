//! Histogram and min/max results, as a context holds them for the queries that read them.
//!
//! Established: a histogram is four per-channel arrays of 256, 1024 or 4096 bins, and a min/max
//! reset seeds four words with 1.0 and four with 0.0, so an unused min/max reads 1.0 and 0.0.
//! Inferred: the reply is the counts bin by bin, red first, and the minima come before the maxima.
//! Approximated: pixel transfers do not tally, so counts stay zero, and the set-up's size is the
//! argument that names one of the three (its position in the token is unknown).

use crate::dev::kona::stream::Stream;

/// The bin counts a histogram may have.
pub const SIZES: [u32; 3] = [256, 1024, 4096];

/// A reply of this many words or more does not fit the return page: the driver reads it through its
/// own request instead (established).
pub const LARGE_REPLY_WORDS: usize = 4093;

#[derive(Clone, Debug, PartialEq)]
pub struct Tally {
    /// Four counts a bin, bin by bin; empty until a set-up.
    counts: Vec<u32>,
    min: [f32; 4],
    max: [f32; 4],
}

impl Default for Tally {
    fn default() -> Self {
        Tally { counts: Vec::new(), min: [1.0; 4], max: [0.0; 4] }
    }
}

impl Tally {
    /// A histogram set-up: the size is the argument that is one of `SIZES`. False when none is.
    pub fn set_up_histogram(&mut self, args: &[u32]) -> bool {
        let Some(&bins) = args.iter().find(|w| SIZES.contains(w)) else { return false };
        self.counts = vec![0; 4 * bins as usize];
        true
    }

    pub fn reset_histogram(&mut self) {
        self.counts.fill(0);
    }

    pub fn reset_min_max(&mut self) {
        (self.min, self.max) = ([1.0; 4], [0.0; 4]);
    }

    /// The histogram reply, empty until a set-up.
    pub fn histogram(&self) -> &[u32] {
        &self.counts
    }

    /// The min/max reply: four minima then four maxima, as float words.
    pub fn min_max(&self) -> Vec<u32> {
        self.min.iter().chain(&self.max).map(|v| v.to_bits()).collect()
    }

    pub fn visit<S: Stream>(&mut self, s: &mut S) {
        let Self { counts: _, min: _, max: _ } = self;
        s.vec_u32(&mut self.counts);
        s.f32s(&mut self.min);
        s.f32s(&mut self.max);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_histogram_is_four_counts_a_bin_at_each_size() {
        let mut t = Tally::default();
        assert!(t.histogram().is_empty());
        for bins in SIZES {
            assert!(t.set_up_histogram(&[0x8024, bins, 0x1907, 0, 0]));
            assert_eq!(t.histogram().len(), 4 * bins as usize);
            assert!(t.histogram().iter().all(|&c| c == 0));
        }
        assert!(!t.set_up_histogram(&[0x8024, 300, 0x1907, 0, 0]), "no documented size");
        assert_eq!(t.histogram().len(), 4 * 4096, "a refused set-up keeps the histogram");
    }

    /// Only the 256-bin reply fits the return page.
    #[test]
    fn only_the_smallest_histogram_reply_fits_the_return_page() {
        assert_eq!(SIZES.map(|bins| 4 * bins as usize >= LARGE_REPLY_WORDS), [false, true, true]);
    }

    #[test]
    fn an_unused_min_max_reads_one_then_zero_and_a_reset_restores_it() {
        let mut t = Tally::default();
        let seeds = [[1.0f32.to_bits(); 4], [0.0f32.to_bits(); 4]].concat();
        assert_eq!(t.min_max(), seeds);
        t.min = [0.25; 4];
        t.max = [0.75; 4];
        t.reset_min_max();
        assert_eq!(t.min_max(), seeds);
    }
}
