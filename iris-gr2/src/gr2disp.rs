//! GR2 on the display refresh thread: vertical retrace and composition.
//!
//! The refresh thread (`crate::display`) runs the frame. The retrace line
//! goes up for the blanking interval; the IOC latches the retrace until the
//! host acknowledges: PORT_CONFIG on Indigo2, HPC3_GEN_CONTROL on Indy
//! (GR2.h "INTERRUPTS"). The vertical status level (EXTIO SG_STAT_0) is
//! held for the blank: the kernel's retrace handler polls it before it
//! writes a pending swap's display mode, and a polling PROM sees both
//! edges. After the blank, when something visible changed, the frame is
//! composed from VRAM, into `screen.fb_rgb` or on the window's GPU: the
//! handler has flipped, and the client draws its next frame in the other
//! buffer.

use crate::disp::Screen;
use crate::display::{Composed, Head, Want};

use super::gr2comp;
use super::re3::{FB_H, FB_W};
use super::Gr2;

#[cfg(feature = "wgpu")]
impl Gr2 {
    /// Compose on `device`; None, from then on, once that fails there.
    pub(crate) fn compose_on(&self, device: &std::sync::Arc<iris_display::wgpu::Gpu>) -> Option<wgpu::Buffer> {
        let mut slot = self.gpu_scanout.lock();
        if !matches!(&*slot, Some((d, _)) if std::sync::Arc::ptr_eq(d, device)) {
            let scanout = super::wgpu::Gr2Scanout::new(device)
                .map_err(|e| eprintln!("iris: GR2 cannot compose on the window's GPU ({e}); composing on the CPU"))
                .ok();
            *slot = Some((device.clone(), scanout));
        }
        let (_, scanout) = slot.as_mut()?;
        let r = self.regs();
        match scanout.as_mut()?.compose(self.vram(), &r.vc1, &r.xmap, &r.dac) {
            Ok(frame) => Some(frame),
            Err(e) => {
                eprintln!("iris: GR2's compose on the GPU failed ({e}); composing on the CPU");
                *scanout = None;
                None
            }
        }
    }
}

impl Head for Gr2 {
    fn vblank_start(&self, _field: u32, _t_ns: u64) {
        // The refresh rate is the guest's: the VC1's table totals at the
        // clock the PLL was programmed for. Anything that does not decode
        // (the early boards' clock generator, tables half loaded) leaves
        // the last timing.
        let timing = {
            let r = self.regs();
            r.vc1.totals().zip(super::debug::pll_hz(&r.pll_last)).map(|(t, pixel_clock_hz)| {
                let fields = t.fields.clamp(1, 2);
                let blank = t.v_total.saturating_sub(t.visible_lines) / fields;
                crate::display::VideoTiming { h_total: t.h_total, v_total: t.v_total, pixel_clock_hz, vblank_lines: if blank != 0 { blank } else { t.v_total / 25 }, fields }
            })
        };
        if let Some(timing) = timing {
            self.head.set_timing(timing);
        }
        if let Some(cb) = self.retrace_cb.lock().clone() {
            cb(true);
        }
    }

    fn vblank_end(&self, _field: u32, _t_ns: u64) {
        if let Some(cb) = self.retrace_cb.lock().clone() {
            cb(false);
        }
        self.trace_flush(false);
    }

    /// On the window's GPU when it presents from one ([`Want::gpu`]), else
    /// into `screen`.
    fn compose(&self, screen: &mut Screen, want: Want) -> Composed {
        (screen.width, screen.height) = (FB_W, FB_H);
        self.presentation_frames.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.presentation_host_read_pixels
            .fetch_add((FB_W * FB_H) as u64, std::sync::atomic::Ordering::Relaxed);
        // Not on a software driver: it takes several times the CPU compose's work.
        #[cfg(feature = "wgpu")]
        let device = want.gpu.as_ref().filter(|d| d.caps.device_type != wgpu::DeviceType::Cpu);
        #[cfg(feature = "wgpu")]
        if let Some(frame) = device.and_then(|d| self.compose_on(d)) {
            return Composed::Gpu { frame, width: FB_W as u32, height: FB_H as u32 };
        }
        let _ = want;
        let r = self.regs();
        gr2comp::compose(self.vram(), &r.vc1, &r.xmap, &r.dac, &mut screen.fb_rgb);
        Composed::Frame
    }

    fn gfifo_pending(&self) -> usize {
        self.hq_fifo.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Gr2Variant;

    #[test]
    fn ordinary_presentation_scans_the_complete_host_framebuffer() {
        // Not started: a started board's refresh thread also presents its first frame.
        let g = crate::test_board::TestBoard::new(Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached()));
        let mut screen = Screen::new();
        let want = Want::default();

        assert!(Head::capture(&*g, &mut screen, want.clone()));
        assert!(matches!(Head::compose(&*g, &mut screen, want.clone()), Composed::Frame));

        let telemetry = g.telemetry_snapshot();
        assert_eq!(telemetry.presentation_frames, 1);
        assert_eq!(telemetry.presentation_host_read_pixels, (FB_W * FB_H) as u64);
    }

    /// With no window and no reader a register write waits for the next one who asks.
    #[test]
    fn a_board_nobody_watches_composes_only_the_frame_asked_for() {
        let g = crate::test_board::TestBoard::new(Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached()));
        let frames = || g.telemetry_snapshot().presentation_frames;
        g.head.frame_now();
        assert_eq!(frames(), 1, "the first frame");
        g.reg_write(0x6c040, 0);
        g.head.frame_now();
        g.head.frame_now();
        assert_eq!(frames(), 1, "nobody watches");
        g.head.request_frame();
        g.head.frame_now();
        assert_eq!(frames(), 2);
        assert!(!g.head.frame_pending());
    }
}
