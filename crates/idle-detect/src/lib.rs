//! Idle-loop detection for one emulated processor.
//!
//! An emulated processor that waits in a loop costs a host core. This crate decides, from
//! what the emulator already knows, whether the processor is in a loop that does nothing
//! until memory or an interrupt changes, so the emulator may park it. It never sleeps,
//! spawns or locks, and it takes no host time.
//!
//! The emulator calls [`Engine::nominate`] at each external interrupt and arms a
//! breakpoint at the interrupted pc, the anchor, when it answers `true`.
#![no_std]
#![forbid(unsafe_code)]

mod config;
mod engine;
mod policy;
mod types;

pub use config::Config;
pub use engine::Engine;
pub use policy::Policy;
pub use types::Snapshot;
