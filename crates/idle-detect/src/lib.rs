//! Idle-loop detection for one emulated processor. `SPEC.md` is the interface.
//!
//! The emulator calls [`Engine::nominate`] at each external interrupt and arms a breakpoint
//! at the anchor it names. At the anchor, [`Engine::prove`] runs one pass of the loop on an
//! interpreter from the processor's own registers, against a read-only view of memory the
//! machine's [`Policy`] gives it. If the pass comes back unchanged, the outcome is
//! [`Outcome::Park`]: the words the processor is waiting on.
#![no_std]
#![forbid(unsafe_code)]

mod config;
mod engine;
mod park;
mod policy;
mod proof;
mod types;

pub use config::Config;
pub use engine::{Engine, Outcome};
pub use park::Input;
pub use policy::Policy;
pub use types::{AccessKind, Reason, Regs, Snapshot};
