//! The set-up of the histogram and min/max extensions, which their parameter queries read back.
//!
//! The pipe's firmware keeps each set-up as it was sent and answers from it (established: kona
//! software/ucode/arm1_functions.md, `arm_histogram`, `arm_minmax` and `InitHistogramState`; the replies,
//! formats/token/command-table.md, tokens 0x105 and 0x10a). Not modelled: nothing counts pixels, so the two
//! result queries get an empty reply.

use crate::defs::*;
use crate::stream::Stream;

const HISTOGRAM: u32 = 0x8024;
const PROXY_HISTOGRAM: u32 = 0x8025;
const HISTOGRAM_WIDTH: u32 = 0x8026;
const HISTOGRAM_FORMAT: u32 = 0x8027;
const HISTOGRAM_RED_SIZE: u32 = 0x8028;
const HISTOGRAM_LUMINANCE_SIZE: u32 = 0x802c;
const HISTOGRAM_SINK: u32 = 0x802d;
const MIN_MAX_FORMAT: u32 = 0x802f;
const MIN_MAX_SINK: u32 = 0x8030;
/// The format before a set-up: GL_RGBA.
const RGBA: u32 = 0x1908;
/// The bits of a counter, the same for every component.
const COUNTER_BITS: u32 = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tally {
    /// Width, format and sink flag of the histogram; width and format of its proxy.
    histogram: [u32; 3],
    proxy: [u32; 2],
    /// Format and sink flag.
    min_max: [u32; 2],
}

impl Default for Tally {
    fn default() -> Self {
        Tally { histogram: [0, RGBA, 0], proxy: [0, RGBA], min_max: [RGBA, 0] }
    }
}

impl Tally {
    /// A histogram set-up: target, width, width less one as a float, format, sink flag.
    pub fn set_up_histogram(&mut self, a: &[u32; 5]) {
        match a[0] {
            PROXY_HISTOGRAM => self.proxy = [a[1], a[3]],
            _ => self.histogram = [a[1], a[3], (a[4] != 0) as u32],
        }
    }

    pub fn set_up_min_max(&mut self, format: u32, sink: u32) {
        self.min_max = [format, (sink != 0) as u32];
    }

    /// The word a parameter query reads; None for a target or name the pipe refuses.
    pub fn parameter(&self, selector: u32, a: &[u32]) -> Option<u32> {
        let [width, format, sink] = self.histogram;
        Some(match (selector, a) {
            (QUERY_MIN_MAX_PARAMETERS, &[MIN_MAX_FORMAT]) => self.min_max[0],
            (QUERY_MIN_MAX_PARAMETERS, &[MIN_MAX_SINK]) => self.min_max[1],
            (QUERY_HISTOGRAM_PARAMETERS, &[HISTOGRAM | PROXY_HISTOGRAM, HISTOGRAM_RED_SIZE..=HISTOGRAM_LUMINANCE_SIZE]) => COUNTER_BITS,
            (QUERY_HISTOGRAM_PARAMETERS, &[HISTOGRAM, HISTOGRAM_WIDTH]) => width,
            (QUERY_HISTOGRAM_PARAMETERS, &[HISTOGRAM, HISTOGRAM_FORMAT]) => format,
            (QUERY_HISTOGRAM_PARAMETERS, &[HISTOGRAM, HISTOGRAM_SINK]) => sink,
            (QUERY_HISTOGRAM_PARAMETERS, &[PROXY_HISTOGRAM, HISTOGRAM_WIDTH]) => self.proxy[0],
            (QUERY_HISTOGRAM_PARAMETERS, &[PROXY_HISTOGRAM, HISTOGRAM_FORMAT]) => self.proxy[1],
            _ => return None,
        })
    }

    pub fn visit<S: Stream>(&mut self, s: &mut S) {
        let Self { histogram, proxy, min_max } = self;
        s.u32s(histogram);
        s.u32s(proxy);
        s.u32s(min_max);
    }
}
