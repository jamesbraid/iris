//! CRIME's rendering engine over RAM the host lends it, shared by iris and QEMU.
//! The host supplies RAM through [`ram::Ram`] and [`ram::RamHost`] and the rest (bus, interrupts) around it.

// Mounted whole, as the sibling crates do; the engine uses part of it.
#[allow(dead_code)]
#[path = "../../../iris-base/src/gfifo.rs"]
mod gfifo;
pub mod host_simd;
pub mod ram;
mod re;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use re::{
    gl_coord, jit_report, jit_shutdown, jit_set_mode, jit_store, re_reg, Engine, StateError, DITHER_ENABLED, MODE_ASYNC, MODE_OFF, MODE_SYNC, TEX_ENV_TRUNC,
    TEX_TRUNC, TEX_WEIGHT_BITS,
};
