//! The KONA engine of iris without the board: the host interface front end,
//! the token layer, raster, store and the X and GL pixel operations, with
//! the headless display transport the replay checks need.
//!
//! The modules are the files under `src/dev/kona`, mounted in place and
//! under the paths iris gives them, so the files build unchanged here and in
//! iris. What they name outside `dev/kona` is either mounted in place too
//! (`gfx_display`, `chunk_store`, `dev::w1`) or a small stand-in
//! (`irq`, `traits`, `physical`, `disp`, `cpu`, `hostinput`) for a part of
//! iris that is the machine's, not the engine's.
// The mounted files' unit tests need iris's Kona board, which is not here, and
// `test = false` does not stop `cargo check --all-targets`: build the test target empty.
#![cfg(not(test))]
#![allow(dead_code, unused_imports, private_interfaces)]

pub use sgi_gpu_core as wgpu;
extern crate self as iris_display;

pub mod cpu;
pub mod dev;
pub use dev::gl;
pub use dev::kona::{back, defs, ident, job, stream, tables};
pub use iris_base::state_toml;
pub use dev::w1;

pub mod config {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WgpuPresent {
        Direct,
        Readback,
    }
}
pub mod devlog;
pub mod ffi;
pub mod disp;
pub mod display;
pub mod status;
pub mod hostinput;
pub mod irq;
pub mod physical;
pub mod traits;

#[path = "../../../iris-display/src/gfx_display.rs"]
pub mod gfx_display;
#[path = "../../../iris-base/src/chunk_store.rs"]
pub mod chunk_store;
pub mod snapshot;
pub use sgi_engine::tile_pool;

/// The device the store and the scan-out may draw on.
pub type SharedGpu = std::sync::Arc<wgpu::Gpu>;
