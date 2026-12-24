//! The host mute: one flag, applied to what every backend is given.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::backend::{Render, RenderInfo};
use crate::format::DeviceFormat;

static MUTED: AtomicBool = AtomicBool::new(false);

/// Silence the host output of every stream, or restore it. The guest sees no
/// change: rings keep draining at the same rate, only the device hears nothing.
pub fn set_muted(muted: bool) { MUTED.store(muted, Relaxed); }

/// Whether [`set_muted`] has silenced the host.
pub fn muted() -> bool { MUTED.load(Relaxed) }

/// The outermost [`Render`] of a stream, so the flag silences every backend alike.
pub(crate) struct Muted(pub(crate) Box<dyn Render>);

impl Render for Muted {
    fn configure(&mut self, format: DeviceFormat) { self.0.configure(format); }

    fn render(&mut self, out: &mut [f32], info: &RenderInfo) {
        self.0.render(out, info);
        if MUTED.load(Relaxed) {
            out.fill(0.0);
        }
    }
}
