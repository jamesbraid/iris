//! Direct presentation (`gpu_present = "direct"`): ordinary drawing, and
//! frames composed for a window presenting on the board's device, move no
//! pixels back to the CPU. Only an explicit observation afterwards does
//! (`clanker/plans/gpu-hardening.md`, phase 1). Newport's counterpart is
//! `ng1/wgpu/direct_tests.rs` `assert_no_plane_traffic`, IMPACT's
//! `mgras_tests.rs` `wgpu_direct_frames_read_nothing_back`.

#![cfg(feature = "wgpu")]

use iris_base::traits::SaveableBoard;
use super::display::rgb_fill;
use super::{gpu_board, pixel, screen_field};
use crate::reader::ScanoutReader;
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
        tick(&v);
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

/// Two readers of a board's frames, a window's on the GPU and one in memory that checks as `display verify` does.
struct Eyes {
    window: ScanoutReader,
    memory: ScanoutReader,
    last: Vec<u32>,
}

impl Eyes {
    fn new(v: &Odyssey) -> Eyes {
        let mut eyes = Eyes { window: ScanoutReader::default(), memory: ScanoutReader::default(), last: Vec::new() };
        eyes.memory.force = true;
        eyes.window.attach(&v.state.shared);
        eyes.memory.attach(&v.state.shared);
        eyes
    }

    /// `changes`: whether the picture is another one since the last look.
    fn look(&mut self, what: &str, changes: bool) {
        let composed = self.window.update_on_gpu().expect(what).is_some();
        self.memory.update_to(None);
        assert_eq!(self.memory.frame != self.last, changes, "{what}: the picture");
        assert_eq!(composed, changes, "{what}: composed for a window");
        assert!(!(changes && self.memory.skipped), "{what}: a stale frame in memory");
        self.last.clone_from(&self.memory.frame);
    }
}

/// The GPU unit, and buffer A of the test screen.
fn on_unit(v: &Odyssey, f: impl FnOnce(&mut crate::gpu_unit::GpuRaster, crate::view::Rows)) {
    v.state.with_stopped_board(|board| {
        let rows = screen_field(board, 0);
        board.raster.run_now(|ctx| f(ctx.gpu.as_mut().expect("the GPU unit"), rows));
    });
}

#[test]
fn an_unchanged_picture_is_left_and_every_change_is_composed() {
    use crate::consts::{cursor, ODSY_DID_MAIN_SHIFT, ODSY_GAMMA_BASE};
    use crate::gpu_unit::{CopyOp, CopySelect};
    let Some(v) = gpu_board("v12") else { return };
    rgb_screen(&v);
    v.state.with_stopped_board(|board| rgb_fill(board, 250, 200, 150, 40, 50, 60, 60));
    tick(&v);
    let saved = v.snapshot_parts().unwrap();

    let steps: [(&str, &dyn Fn()); 15] = [
        ("drawing", &|| {
            v.state.with_stopped_board(|board| rgb_fill(board, 50, 100, 150, 70, 50, 80, 60));
            tick(&v);
        }),
        ("a copy", &|| {
            on_unit(&v, |gpu, rows| {
                let op = CopyOp { src: [rows.v; 2], select: CopySelect::Fixed(0), dst: rows.v, size: (10, 5), src_xy: (40, 50), dst_xy: (100, 50), mirror: (false, false), raw: true, byte_mask: None, filter: None, window: None };
                gpu.copy(&op).unwrap();
            })
        }),
        ("a front-end store", &|| {
            on_unit(&v, |_, rows| rows.store_word(200, 50, 0x20ff_40ff));
            tick(&v);
        }),
        ("an uploaded region", &|| {
            on_unit(&v, |gpu, rows| {
                crate::view::Rows::new(rows.mem().untracked(), rows.v).store_word(300, 50, 0x40ff_20ff);
                gpu.upload_region(&rows.v, 300, 50, 300, 50);
            })
        }),
        ("words written", &|| on_unit(&v, |gpu, rows| gpu.write_words(rows.v.addr(400, 50) & !7, &[!0]))),
        ("a window id", &|| {
            v.state.with_stopped_board(|board| board.dest_mem().did.store1(45, 55, 1 << ODSY_DID_MAIN_SHIFT));
            tick(&v);
        }),
        ("the cursor", &|| {
            for i in 0..cursor::COLOUR_COUNT {
                v.state.shared.regs.set_cursor((cursor::COLOURS + i) as usize, u32::MAX);
            }
            v.state.shared.regs.set_cursor(cursor::POSITION as usize, 500 << 16 | 500);
            v.state.shared.regs.set_cursor(cursor::CONTROL as usize, cursor::CTL_ENABLE | cursor::CTL_CROSSHAIR);
        }),
        ("a cursor move", &|| v.state.shared.regs.set_cursor(cursor::POSITION as usize, 501 << 16 | 500)),
        ("the colour map", &|| (0..0x600).for_each(|i| v.state.shared.regs.set_lut((ODSY_GAMMA_BASE + i) as usize, 0x3ff - i * 0x3ff / 0x5ff))),
        ("a buffer swap", &|| v.state.front.lock().displayed_buffer = u32::MAX),
        ("the swap back", &|| v.state.front.lock().displayed_buffer = 0),
        ("a video mode", &|| {
            let mode = crate::scanout::ScanoutMode { width: 1024, height: 768, frame_clocks: 1344 * 806, clock_hz: 65_000_000, line_clocks: 1344, blank_lines: 38, fields: 1 };
            v.state.shared.publish_mode(mode);
        }),
        ("cleared memory", &|| on_unit(&v, |gpu, _| gpu.clear_all())),
        ("a restored snapshot", &|| v.restore_snapshot_parts(&saved.0, &saved.1).unwrap()),
        ("memory restored alone", &|| on_unit(&v, |gpu, rows| {
            crate::view::Rows::new(rows.mem().untracked(), rows.v).store_word(210, 50, 0x20ff_40ff);
            gpu.reseed_from_mirror().unwrap();
        })),
    ];
    let mut eyes = Eyes::new(&v);
    eyes.look("the first frame", true);
    for (what, change) in steps {
        change();
        eyes.look(what, true);
        eyes.look(what, false);
        eyes.look(what, false);
        assert!(eyes.memory.skipped, "{what}: the frame in memory is left after");
    }
}

/// A window on the board's device.
struct Window(std::sync::Arc<iris_display::wgpu::Gpu>);

impl iris_display::display::Renderer for Window {
    fn present(&mut self, _: &crate::disp::Screen, _: &[u32]) {}
    fn gpu(&self) -> Option<std::sync::Arc<iris_display::wgpu::Gpu>> {
        Some(self.0.clone())
    }
}

#[test]
fn a_window_composes_an_unchanged_picture_once_and_a_screenshot_still_gets_it() {
    let Some(v) = gpu_board("v12") else { return };
    rgb_screen(&v);
    v.state.with_stopped_board(|board| rgb_fill(board, 250, 250, 250, 40, 50, 60, 60));
    tick(&v);
    let scanout = v.state.shared.gpu_scanout.get().expect("the GPU scan-out");
    let frames = |n: usize| {
        for _ in 0..n {
            v.display.head.frame_now();
        }
        scanout.lock().counts().0
    };
    *v.display.renderer().lock() = Some(Box::new(Window(scanout.lock().gpu())));
    assert_eq!(frames(10), 1, "one frame for the window");
    assert_eq!(scanout.lock().counts().1, 0, "nothing read back");
    v.display.head.request_frame();
    assert_eq!(frames(1), 2, "the frame asked for");
    assert!(!v.display.head.frame_pending());
    assert_ne!(v.display.screen().lock().fb_rgb[55 * crate::disp::FB_STRIDE + 45] & 0xff_ffff, 0, "it shows the fill");
    assert_eq!(frames(10), 3, "one more for the window");
}

/// A frame composed for a window alone is composed again for a reader in memory, which has not seen it.
#[test]
fn a_frame_left_on_the_gpu_still_reaches_memory() {
    let Some(v) = gpu_board("v12") else { return };
    rgb_screen(&v);
    let mut reader = ScanoutReader::default();
    reader.attach(&v.state.shared);
    // Until nothing is left to compose for the stores above.
    while !matches!(reader.update_to(None), crate::reader::Composed::No) {}
    let before = reader.frame.clone();
    v.state.with_stopped_board(|board| rgb_fill(board, 250, 250, 250, 40, 50, 60, 60));
    tick(&v);
    assert!(reader.update_on_gpu().expect("a frame").is_some());
    assert!(!matches!(reader.update_to(None), crate::reader::Composed::No));
    assert!(reader.frame != before, "memory has the fill");
}

/// A write that lands while a frame is composed is in the next one.
#[test]
fn a_write_during_a_compose_is_not_lost() {
    let Some(v) = gpu_board("v12") else { return };
    rgb_screen(&v);
    let mut reader = ScanoutReader::default();
    reader.attach(&v.state.shared);
    reader.update_to(None);
    for round in 0..40u32 {
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_micros(200 * (round % 20) as u64));
                v.state.with_stopped_board(|board| rgb_fill(board, 5 * round + 10, 0, 0, 40, 50, 60, 60));
                tick(&v);
            });
            while !writer.is_finished() {
                reader.update_to(None);
            }
        });
        while !matches!(reader.update_to(None), crate::reader::Composed::No) {}
        let mut fresh = ScanoutReader::default();
        fresh.attach(&v.state.shared);
        fresh.update_to(None);
        assert!(reader.frame == fresh.frame, "round {round}: the last frame is stale");
    }
}

/// A window sees the picture after the machine stops and starts, though nothing drew since.
#[test]
fn a_window_shows_a_still_picture_after_a_stop_and_start() {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    struct Shows(std::sync::Arc<iris_display::wgpu::Gpu>, std::sync::Arc<AtomicU32>);
    impl iris_display::display::Renderer for Shows {
        fn present(&mut self, _: &crate::disp::Screen, _: &[u32]) {}
        fn gpu(&self) -> Option<std::sync::Arc<iris_display::wgpu::Gpu>> {
            Some(self.0.clone())
        }
        fn present_gpu_frame(&mut self, _: &wgpu::Buffer, _: u32, _: u32, _: Option<&[u32]>, _: &[u32]) {
            self.1.fetch_add(1, Relaxed);
        }
    }
    let Some(v) = gpu_board("v12") else { return };
    rgb_screen(&v);
    // Else the stop sends the screen up, and the second run has a new frame to show.
    tick(&v);
    let scanout = v.state.shared.gpu_scanout.get().expect("the GPU scan-out");
    let gpu = scanout.lock().gpu();
    for run in 0..2 {
        let shows = std::sync::Arc::new(AtomicU32::new(0));
        *v.display.renderer().lock() = Some(Box::new(Shows(gpu.clone(), shows.clone())));
        crate::traits::Device::start(&*v);
        let by = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while shows.load(Relaxed) == 0 && std::time::Instant::now() < by {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        crate::traits::Device::stop(&*v);
        assert_ne!(shows.load(Relaxed), 0, "run {run}: the window has a frame");
        assert_eq!(scanout.lock().counts().0, 1, "run {run}: composed once, then shown again");
    }
}

/// The child of `display_verify_reports_a_write_nobody_counted`: the switch is the whole process's.
#[test]
#[ignore = "turns display verify on for the process"]
fn display_verify_child() {
    use std::sync::atomic::Ordering::Relaxed;
    let v = gpu_board("v12").expect("the parent has a GPU");
    rgb_screen(&v);
    tick(&v);
    let shared = &v.state.shared;
    let want = Want { readback: false, gpu: shared.gpu_scanout.get().map(|s| s.lock().gpu()) };
    let compose = || {
        for _ in 0..3 {
            v.display.compose(shared, &mut v.display.screen().lock(), want.clone());
        }
    };
    let fill = |x| {
        v.state.with_stopped_board(|board| rgb_fill(board, 250, 200, 150, x, 50, x + 20, 60));
        tick(&v);
    };
    compose();
    iris_display::display::verify::command(&["verify", "on"]).unwrap();
    fill(40);
    compose();
    eprintln!("now a write nobody counted");
    let counted = shared.gpu_written.load(Relaxed);
    fill(80);
    shared.gpu_written.store(counted, Relaxed);
    compose();
}

/// `display verify` on the GPU unit is silent about a change that was noticed, and reports one that was not.
#[test]
fn display_verify_reports_a_write_nobody_counted() {
    if gpu_board("v12").is_none() {
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::present::display_verify_child", "--ignored", "--nocapture"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&child.stderr);
    assert!(child.status.success(), "{said}");
    let (noticed, missed) = said.split_once("now a write nobody counted").expect("the child ran");
    assert!(!noticed.contains("missed change"), "{said}");
    assert_eq!(missed.matches("vpro: missed change #1 in (80, 50)-(").count(), 1, "{said}");
}
