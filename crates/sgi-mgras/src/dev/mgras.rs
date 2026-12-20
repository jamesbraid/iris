//! The files of `src/dev/mgras` the engine is made of, in place: the HQ3
//! command parser, the GE11 stand-in, the raster engine, the texture
//! engine and the display side: the display control bus and the scan-out.

#[path = "../../../../iris-mgras/src/dcb.rs"]
pub mod dcb;
#[path = "../../../../iris-mgras/src/fixed.rs"]
pub mod fixed;
#[path = "../../../../iris-mgras/src/frame.rs"]
pub mod frame;
#[path = "../../../../iris-mgras/src/ge11.rs"]
pub mod ge11;
#[path = "../../../../iris-mgras/src/gl.rs"]
pub mod gl;
#[path = "../../../../iris-mgras/src/hostmem.rs"]
pub mod hostmem;
#[path = "../../../../iris-mgras/src/hq3.rs"]
pub mod hq3;
#[path = "../../../../iris-mgras/src/microcode.rs"]
pub mod microcode;
#[path = "../../../../iris-mgras/src/pixmem.rs"]
pub mod pixmem;
#[path = "../../../../iris-mgras/src/plain.rs"]
pub mod plain;
#[path = "../../../../iris-mgras/src/pixpipe.rs"]
pub mod pixpipe;
#[path = "../../../../iris-mgras/src/quirks.rs"]
pub mod quirks;
#[path = "../../../../iris-mgras/src/rss.rs"]
pub mod rss;
#[cfg(feature = "gr4-jit")]
#[path = "../../../../iris-mgras/src/rss_jit/mod.rs"]
pub mod rss_jit;
#[path = "../../../../iris-mgras/src/te1.rs"]
pub mod te1;
#[cfg(test)]
#[path = "../../../../iris-mgras/src/test_gen.rs"]
pub mod test_gen;
#[path = "../../../../iris-mgras/src/wgpu/mod.rs"]
pub mod wgpu;

pub use gl::Gl;

pub mod back;
pub mod display;
pub mod engine;

#[cfg(test)]
mod test_board;
#[cfg(test)]
pub use test_board::{record, Mgras};
#[cfg(test)]
#[path = "../../../../iris-mgras/src/mgras_tests.rs"]
mod mgras_tests;
