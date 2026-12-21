//! The GR2 (Express) engine of iris without the board's machine side.
//!
//! The modules are the files under `src/dev/gr2`, mounted in place and under
//! the paths iris gives them, so the files build unchanged here and in iris.
//! What they reach in the rest of iris is a small stand-in here: the bus
//! result types, the display types and the log macros. The board's retrace
//! and display thread, its monitor commands and the TOML snapshot stay with
//! iris; the shell paces the retrace and composes through `BoardEngine`.
#![allow(dead_code, unused_imports, private_interfaces, unexpected_cfgs)]

#[path = "../../../iris-base/src/perfetto_macros.rs"]
mod perfetto_macros;
pub use perfetto_macros::{PfBits, PfLevel, PfValue};

#[cfg(feature = "gpu")]
pub use sgi_gpu_core as wgpu;

pub mod devlog;
pub mod disp;
pub mod display;
pub mod status;
pub mod gfifo;
pub mod gfx_display;
pub mod host_simd;
pub mod jit;
pub mod traits;

#[cfg(test)]
#[path = "../../../iris-base/src/test_board.rs"]
mod test_board;
#[cfg(test)]
#[path = "../../../src/test_frame_pin.rs"]
mod test_frame_pin;

pub mod dev;
pub use dev::gl;
pub use dev::gr2::Gr2Variant;
// The mounted RE3 JIT names the raster as `crate::re3`, as in iris-gr2.
pub use dev::gr2::re3;
#[cfg(test)]
pub(crate) use dev::gr2::re3_tests;
pub mod ffi;

/// The board's handle on the host GPU (`wgpu::Gpu::share`). Without the `gpu` feature none exists.
#[cfg(feature = "gpu")]
pub type SharedGpu = std::sync::Arc<wgpu::Gpu>;
#[cfg(not(feature = "gpu"))]
pub enum SharedGpu {}
