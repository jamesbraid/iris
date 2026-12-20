//! The TOML state helpers of iris's `snapshot`, which `dev/w1` and the
//! board's NIC save state read.

#[path = "../../../iris-base/src/state_toml.rs"]
mod state;

pub use state::*;
