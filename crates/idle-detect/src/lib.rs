//! Idle-loop detection for one emulated processor. `SPEC.md` is the interface.
//!
//! The emulator calls [`Engine::nominate`] at each external interrupt and arms a breakpoint
//! at the anchor it names. At the anchor, [`Engine::prove`] runs one pass of the loop on an
//! interpreter from the processor's own registers, against a read-only view of memory the
//! machine's [`Policy`] gives it. If the pass comes back unchanged, the outcome is
//! [`Outcome::Park`]: the words the processor is waiting on.
#![cfg_attr(not(any(feature = "ffi", feature = "mutate")), no_std)]
#![cfg_attr(not(feature = "ffi"), forbid(unsafe_code))]

extern crate alloc;

mod config;
mod engine;
#[cfg(feature = "ffi")]
mod ffi;
mod mutate;
mod park;
mod policy;
mod proof;
mod types;

pub use config::Config;
pub use engine::{Engine, Outcome};
pub use park::Input;
pub use policy::Policy;
pub use types::{AccessKind, Reason, Regs, Snapshot};

/// Test-only (feature `mutate`, off by default; hidden from the docs): weaken one refusal
/// at a time on this thread.
#[cfg(feature = "mutate")]
#[doc(hidden)]
pub mod test_hooks {
    pub use crate::mutate::{set, Mutant};
}
