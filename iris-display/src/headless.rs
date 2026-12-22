//! The headless interface every graphics board exposes for a shell that drives
//! it without a machine (an emulator's device model, a fuzzer).
//!
//! A board's headless surface is its existing public traits — `BusDevice` (the
//! command stream, with `BUS_OK`/`BUS_BUSY`/`BUS_ERR` back-pressure), `Device`
//! (`start`/`stop`), `Saveable`/`Resettable` (snapshot) — plus this small
//! extension: a frame read, pacing and timing queries, the activity hooks a
//! pump schedules on, and a fault report. The logic that turns these into an
//! engine (flow control, an event queue, a C ABI) is the shell's, not the
//! board's.

use crate::traits::{BusDevice, Device};

#[cfg(feature = "wgpu")]
use std::sync::Arc;

/// Frame timing a shell paces retrace by, from the guest's display registers:
/// `(frame_clocks, clock_hz, fields, lines, epoch_ns, generation)`.
pub type HeadTiming = (u64, u32, u32, u32, u64, u64);

/// What a shell registers to be woken by the board's own thread: `retire`
/// each time stores retire (queued room returns), `idle` each time a slice
/// ends (the first moment the board can report idle). Both may only schedule
/// the shell's pump; they must not call back into the board.
pub type Activity = (Box<dyn Fn() + Send + Sync>, Box<dyn Fn() + Send + Sync>);

/// A graphics board driven without a machine. Construct it with the board's
/// own headless constructor (a `Config` plus guest memory and an interrupt
/// route, which differ per board); drive the command stream through
/// [`BusDevice`]; read frames and pace with these.
pub trait Headless: BusDevice + Device + Send + Sync {
    /// Compose the current frame into `out` (0x00RRGGBB words, one head).
    /// None while no video mode is programmed. May wait for queued drawing.
    fn scanout(&mut self, out: &mut Vec<u32>) -> Option<(u32, u32)>;

    /// Wall time the board's threads have spent running stores, in
    /// nanoseconds: how busy it is, for a shell that paces on it.
    fn busy_ns(&self) -> u64;

    /// The scan-out mode the guest's display registers describe.
    fn mode_size(&self) -> (u32, u32);

    /// The frame timing the guest loaded, for a shell that paces retrace.
    fn head_timing(&self) -> Option<HeadTiming>;

    /// Register the activity hooks (see [`Activity`]).
    fn on_activity(&self, retire: Box<dyn Fn() + Send + Sync>, idle: Box<dyn Fn() + Send + Sync>);

    /// The sticky host-GPU failure, if one has been reported: every command
    /// then faults.
    fn fault(&self) -> Option<String>;

    /// A GPU the board draws on, if it was built with one (a shell lends its
    /// own to scan out on the host GPU).
    #[cfg(feature = "wgpu")]
    fn gpu(&self) -> Option<Arc<crate::wgpu::Gpu>> {
        None
    }
}
