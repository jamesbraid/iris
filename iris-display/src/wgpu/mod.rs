//! Host-GPU rasterisation on wgpu.
//!
//! IMPACT's RSS engines and the VPro raster unit can use compute kernels in
//! place of their CPU raster paths, and IMPACT, VPro and Newport compose
//! their display on the GPU through `scanout`. Newport's own GPU raster
//! (`iris-ng1/src/wgpu`, the resident planes) is built for tests only; GR2
//! has no GPU raster unit yet. The board's
//! memory lives in a GPU buffer that nothing on the CPU maps: every read of
//! it is a readback. This module is the part every board shares; the
//! board-specific kernels and the glue that turns its register words into
//! batch records live in `src/dev/<board>/wgpu`. The design is in
//! `clanker/plans/wgpu-raster.md`.
//!
//! The shape of the work:
//!
//! - A **batch** is a run of primitives in submission order with the state
//!   each one was issued under. The CPU side (`batch`) appends a fixed-size
//!   *setup record* per primitive and a *state slot* per distinct state;
//!   a record names its slot. A batch closes when something has to observe
//!   memory (a readback, a frame end), when it is full, or on a time cap.
//! - The **bin** kernel (`shaders/bin.wgsl`) gives every 8x8 tile a bitmask
//!   over the batch's primitives and appends each touched tile to a busy
//!   list. Setting bits commutes, and the bit position is the primitive
//!   index, so the tile's list is in submission order without a sort.
//! - The **raster** kernel (`shaders/raster.wgsl` around the board's
//!   `arch_*` hooks) runs one 64-lane workgroup per busy tile, dispatched
//!   indirectly from the busy count. The workgroup is the tile's only
//!   writer for the batch, walks its mask in order and stores pixels
//!   itself, so primitive order per pixel needs no atomics and no
//!   cross-workgroup synchronisation.
//!
//! `device` opens the adapter and holds the queue; `shader` assembles WGSL
//! from the files on disk (`include_str!`, with `#include`); `tiles` is the
//! tile geometry and the buffer layouts both sides agree on; `memory` is a
//! board's memory on the GPU with uploads and readbacks; `batch` is the
//! recorder and the two dispatches. `present` (a window's surface, behind
//! the `present` feature) is the one part that needs a window system.

pub mod batch;
pub mod device;
pub mod gate;
pub mod host;
pub mod import;
pub mod memory;
#[cfg(feature = "present")]
pub mod present;
pub mod scanout;
pub mod shader;
pub mod tiles;

#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "test-support"))]
pub mod test_gpu;

/// Library fragments a board's shaders may `#include`.
pub mod library {
    use super::shader::Fragment;

    /// 64-bit integers on two u32 halves, with a correctly rounded
    /// conversion to f32 (`shaders/i64.wgsl`).
    pub const I64: Fragment = Fragment::new("i64.wgsl", include_str!("shaders/i64.wgsl"));
    /// A correctly rounded f32 division (`shaders/float.wgsl`).
    pub const FLOAT: Fragment = Fragment::new("float.wgsl", include_str!("shaders/float.wgsl"));
    /// 64- and 128-bit integer products and shifts (`shaders/wide.wgsl`;
    /// includes `I64`).
    pub const WIDE: Fragment = Fragment::new("wide.wgsl", include_str!("shaders/wide.wgsl"));
    /// IEEE double add, subtract, multiply, floor and ceil on integer
    /// halves, rounded as the host rounds (`shaders/f64.wgsl`; includes
    /// `WIDE`).
    pub const F64: Fragment = Fragment::new("f64.wgsl", include_str!("shaders/f64.wgsl"));
    /// Byte-order maths for guest memory on host words
    /// (`shaders/mem.wgsl`; needs `MEM_BIG_ENDIAN`).
    pub const MEM: Fragment = Fragment::new("mem.wgsl", include_str!("shaders/mem.wgsl"));
    /// Loads and stores on imported guest RAM, a binding array of slices
    /// (`shaders/mem_imported.wgsl`; includes `MEM`).
    pub const MEM_IMPORTED: Fragment = Fragment::new("mem_imported.wgsl", include_str!("shaders/mem_imported.wgsl"));
    /// The same accessors over a plain word buffer
    /// (`shaders/mem_buffer.wgsl`; includes `MEM`).
    pub const MEM_BUFFER: Fragment = Fragment::new("mem_buffer.wgsl", include_str!("shaders/mem_buffer.wgsl"));
}

pub use batch::{ArchShaders, Batch, BatchPipelines, Full, SlotChanges};
#[cfg(feature = "present")]
pub use device::set_display;
pub use device::{set_bind_group, Gpu, GpuOptions};
pub use memory::GpuMemory;
pub use import::ImportedMemory;
#[cfg(feature = "present")]
pub use present::{Frame, Placement, Placer, Presenter, Window};
// Used by the boards' scan-out kernels in iris, not by this crate.
#[allow(unused_imports)]
pub(crate) use scanout::defines;
pub use scanout::{storage_layout, Scanout, ScanoutPipeline, ScanoutShaders};
pub use shader::{Fragment, Source};
pub use tiles::{TileBox, TileGrid, TILE_H, TILE_W};
