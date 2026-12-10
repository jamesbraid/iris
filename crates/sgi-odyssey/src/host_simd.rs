//! The host's SIMD level for the mounted pipeline kernels: iris's `host_simd` also lets `IRIS_SIMD` cap it
//! and builds the JIT targets, neither of which the engine crate has.

use std::sync::LazyLock;

use fearless_simd::Level;

static LEVEL: LazyLock<Level> = LazyLock::new(Level::new);

pub fn level() -> Level {
    *LEVEL
}
