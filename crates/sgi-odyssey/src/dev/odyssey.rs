//! The files of `src/dev/odyssey` the engine is made of, in place: command
//! decode to the raster back end and the scan-out compose. Not here: the
//! processor-facing board (`mod.rs`), the refresh thread's window
//! (`display.rs`), the monitor and the snapshot word streams.

#[path = "../../../../iris-odyssey/src/bits.rs"]
pub mod bits;
#[path = "../../../../iris-odyssey/src/consts.rs"]
pub mod consts;
#[path = "../../../../iris-odyssey/src/field.rs"]
pub mod field;
#[path = "../../../../iris-odyssey/src/vram.rs"]
pub mod vram;
#[path = "../../../../iris-odyssey/src/view.rs"]
pub mod view;
#[path = "../../../../iris-odyssey/src/logic.rs"]
pub mod logic;
#[path = "../../../../iris-odyssey/src/depth_word.rs"]
pub mod depth_word;
#[path = "../../../../iris-odyssey/src/clip.rs"]
pub mod clip;
#[path = "../../../../iris-odyssey/src/assembly.rs"]
pub mod assembly;
#[path = "../../../../iris-odyssey/src/gpu_unit.rs"]
pub mod gpu_unit;
#[path = "../../../../iris-odyssey/src/pipe/mod.rs"]
pub mod pipe;
#[path = "../../../../iris-odyssey/src/wgpu/mod.rs"]
pub mod wgpu;

#[path = "../../../../iris-odyssey/src/board.rs"]
pub mod board;
#[path = "../../../../iris-odyssey/src/command.rs"]
pub mod command;
#[path = "../../../../iris-odyssey/src/context.rs"]
pub mod context;
#[path = "../../../../iris-odyssey/src/copy.rs"]
pub mod copy;
#[path = "../../../../iris-odyssey/src/dma.rs"]
pub mod dma;
#[path = "../../../../iris-odyssey/src/draw.rs"]
pub mod draw;
#[path = "../../../../iris-odyssey/src/fifo.rs"]
pub mod fifo;
#[path = "../../../../iris-odyssey/src/frame.rs"]
pub mod frame;
#[path = "../../../../iris-odyssey/src/geometry.rs"]
pub mod geometry;
#[path = "../../../../iris-odyssey/src/gl.rs"]
pub mod gl;
#[path = "../../../../iris-odyssey/src/interface.rs"]
pub mod interface;
#[path = "../../../../iris-odyssey/src/mmio.rs"]
pub mod mmio;
#[path = "../../../../iris-odyssey/src/pixel_dma.rs"]
pub mod pixel_dma;
#[path = "../../../../iris-odyssey/src/pixel_write.rs"]
pub mod pixel_write;
#[path = "../../../../iris-odyssey/src/raster_unit.rs"]
pub mod raster_unit;
#[path = "../../../../iris-odyssey/src/reader.rs"]
pub mod reader;
#[path = "../../../../iris-odyssey/src/record.rs"]
pub mod record;
#[path = "../../../../iris-odyssey/src/registers.rs"]
pub mod registers;
#[path = "../../../../iris-odyssey/src/resolve.rs"]
pub mod resolve;
#[path = "../../../../iris-odyssey/src/scanout.rs"]
pub mod scanout;
#[path = "../../../../iris-odyssey/src/state.rs"]
pub mod state;
#[path = "../../../../iris-odyssey/src/trace.rs"]
pub mod trace;
#[path = "../../../../iris-odyssey/src/worker.rs"]
pub mod worker;
#[path = "../../../../iris-odyssey/src/display_fifo.rs"]
pub mod display_fifo;
// The fill-rate benchmark that depth_word's and the raster's tests draw scenes with.
#[cfg(test)]
#[path = "../../../../iris-odyssey/src/raster_bench.rs"]
pub mod raster_bench;

pub mod back;
pub mod engine;

/// Carries a board interrupt packet into a machine's crosstalk fabric: the
/// destination widget, the address within it, the vector, and whether the
/// source rose or fell. iris's `Odyssey` defines the same type.
pub type PacketSender = std::sync::Arc<dyn Fn(u8, u64, u8, bool) -> bool + Send + Sync>;
