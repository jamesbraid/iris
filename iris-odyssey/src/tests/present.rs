//! Direct presentation (`gpu_present = "direct"`): ordinary drawing, and
//! frames composed for a window presenting on the board's device, move no
//! pixels back to the CPU. Only an explicit observation afterwards does
//! (`clanker/plans/gpu-hardening.md`, phase 1). Newport's counterpart is
//! `ng1/wgpu/direct_tests.rs` `assert_no_plane_traffic`, IMPACT's
//! `mgras_tests.rs` `wgpu_direct_frames_read_nothing_back`.

#![cfg(feature = "wgpu")]

use super::display::rgb_fill;
use super::{gpu_board, pixel};
use crate::Odyssey;
use iris_display::display::{Composed, Want};

/// The GPU unit's observations that moved bytes: (reason, calls, bytes).
fn observed(v: &Odyssey) -> Vec<(&'static str, u64, u64)> {
    v.state.with_stopped_board(|board| {
        board.raster.run_now(|ctx| {
            ctx.gpu.as_ref().expect("the GPU unit").observation_counts().filter(|(_, calls, _)| *calls != 0).collect()
        })
    })
}

/// The test screen, its windows RGB through a gamma ramp but for id 1, an index one.
fn rgb_screen(v: &Odyssey) {
    use crate::consts::{dispmode, ODSY_GAMMA_BASE, ODSY_GAMMA_GROUP};
    v.state.with_stopped_board(|board| {
        board.test_screen();
        for i in 0..0x600u32 {
            let v = i * 0x3ff / 0x5ff;
            board.regs().set_lut((ODSY_GAMMA_BASE + i) as usize, v << 20 | v << 10 | v);
        }
        for id in 0..dispmode::COUNT {
            let group = if id == 1 { 0 } else { ODSY_GAMMA_GROUP };
            board.regs().set_dispmode(id as usize, 0x0096_4000 | 0xa << 9 | group << dispmode::GROUP_SHIFT);
        }
    });
}

/// The end of a run of stores, as the raster thread tells the unit.
fn tick(v: &Odyssey) {
    v.state.with_stopped_board(|board| board.raster.run_now(|ctx| ctx.gpu.as_mut().expect("the GPU unit").tick(true, 0)));
}

#[test]
fn direct_frames_read_nothing_back() {
    let Some(v) = gpu_board("v12") else { return };
    v.state.with_stopped_board(|board| board.test_screen());
    let want = Want { readback: false, gpu: v.state.shared.gpu_scanout.get().map(|s| s.lock().gpu()) };
    for (k, colour) in [(1, 2, 3), (4, 5, 6), (7, 8, 9)].into_iter().enumerate() {
        let x = 40 + 20 * k as u32;
        v.state.with_stopped_board(|board| rgb_fill(board, colour.0, colour.1, colour.2, x, 50, x + 10, 60));
        let mut screen = v.display.screen().lock();
        let composed = v.display.compose(&v.state.shared, &mut screen, want.clone());
        assert!(matches!(composed, Composed::Gpu { .. }), "frame {k} stays on the GPU");
    }
    let scanout = v.state.shared.gpu_scanout.get().expect("the GPU scan-out").lock().counts();
    assert_eq!(scanout, (3, 0), "three frames composed, no bytes read back");
    assert_eq!(observed(&v), [], "no sync while drawing and presenting");

    // An explicit observation syncs, is counted, and shows the GPU drew.
    v.state.with_stopped_board(|board| {
        assert_eq!(pixel(board, 0, 45, 55), 0x0102_03ff);
        assert_eq!(pixel(board, 0, 85, 55), 0x0708_09ff);
    });
    assert!(observed(&v).iter().any(|(_, _, bytes)| *bytes != 0), "the observation is counted");
    let scanout = v.state.shared.gpu_scanout.get().expect("the GPU scan-out").lock().counts();
    assert_eq!(scanout.1, 0, "an observation is not a frame readback");
}

#[test]
fn a_board_nobody_watches_reads_back_only_the_frames_asked_for() {
    let Some(v) = gpu_board("v12") else { return };
    rgb_screen(&v);
    let frames = |n: usize| {
        for _ in 0..n {
            v.display.head.frame_now();
        }
        v.state.shared.gpu_scanout.get().expect("the GPU scan-out").lock().counts().0
    };
    assert_eq!(frames(10), 1, "the first frame, then none");
    let shown = || v.display.screen().lock().fb_rgb[55 * crate::disp::FB_STRIDE + 45] & 0xff_ffff;
    let before = shown();
    v.state.with_stopped_board(|board| rgb_fill(board, 250, 250, 250, 40, 50, 60, 60));
    tick(&v);
    assert_eq!((frames(10), shown()), (1, before), "nobody sees the fill");
    v.display.head.request_frame();
    assert_eq!(frames(10), 2, "the frame asked for");
    assert_ne!(shown(), before, "it shows the fill");
}
