//! The IMPACT raster engine of iris without the board.
//!
//! The modules are the files under `src/dev/mgras`, mounted in place and
//! under the paths iris gives them, so the files build unchanged here and in
//! iris.
#![allow(dead_code, unused_imports, private_interfaces)]

pub use sgi_gpu_core as wgpu;
extern crate self as iris_display;
extern crate self as iris_base;
pub use dev::gl;
pub use dev::bayer as rgb_pack;
pub use dev::mgras::{fixed, pixmem, plain, rss, te1};
#[path = "../../../iris-display/src/vc2.rs"]
pub mod vc2;

#[path = "../../../iris-base/src/perfetto_macros.rs"]
mod perfetto_macros;

pub mod disp;
pub mod display;
pub mod host_simd;
pub mod jit;
pub mod ffi;
pub mod locks;
pub mod dev;

#[path = "../../../iris-base/src/gpu_fault.rs"]
pub mod gpu_fault;

pub mod gfx_display {
    pub use crate::config::GraphicsBoard;
}

/// Stand-ins for the parts of iris the mounted whole-board tests name.
pub mod config {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum GraphicsBoard {
        SolidImpact,
        HighImpact,
        MaxImpact,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RasterUnit {
        Cpu,
        Wgpu,
    }
}

pub mod traits {
    pub const BUS_OK: u32 = 0;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct MachineFatal {
        pub source: &'static str,
        pub message: String,
    }

    impl MachineFatal {
        pub fn new(source: &'static str, message: impl Into<String>) -> Self {
            Self { source, message: message.into() }
        }
    }

    pub struct BusRead8 {
        pub data: u8,
    }

    impl BusRead8 {
        pub fn ok(data: u8) -> Self {
            BusRead8 { data }
        }
    }

    pub struct BusRead32 {
        pub data: u32,
    }

    impl BusRead32 {
        pub fn ok(data: u32) -> Self {
            BusRead32 { data }
        }
    }

    /// What the tests' host memory implements; the engine's shell hands the engine RAM another way.
    pub trait BusDevice: Send + Sync {
        fn read8(&self, addr: u64) -> BusRead8;
        fn write8(&self, addr: u64, val: u8) -> u32;
        fn read32(&self, addr: u64) -> BusRead32;
        /// Big-endian doublewords from `addr`, as iris's RAM answers a block read; bytes by default.
        fn read_block(&self, addr: u64, buf: &mut [u64]) -> u32 {
            for (i, w) in buf.iter_mut().enumerate() {
                *w = (0..8).fold(0, |a, k| a << 8 | self.read8(addr + 8 * i as u64 + k).data as u64);
            }
            BUS_OK
        }
    }
}
