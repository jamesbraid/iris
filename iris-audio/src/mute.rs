//! The host mute: one flag, applied to what every backend is given.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::backend::{Render, RenderInfo};
use crate::format::DeviceFormat;

static MUTED: AtomicBool = AtomicBool::new(false);

/// Silence the host output of every stream, or restore it. The guest sees no
/// change: its frames are taken at the same rate.
pub fn set_muted(muted: bool) { MUTED.store(muted, Relaxed); }

/// The outermost [`Render`] of a stream, outside the tee, so a recording keeps the sound.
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
