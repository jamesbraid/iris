//! What the engine takes from iris-display's `disp`: the frame buffer size and the VC2 timing decoders.

pub use crate::vc2::{decode_vc2_timings, decode_vc2_totals, Vc2Totals};

/// Row stride of every display buffer, in pixels (iris-display's `disp::FB_STRIDE`).
pub const FB_STRIDE: usize = 2048;
/// Rows of the display buffers (iris-display's `disp::FB_MAX_H`).
pub const FB_MAX_H: usize = 2048;
