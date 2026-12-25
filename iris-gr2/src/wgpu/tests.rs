//! The GPU compose against the CPU one, through the board's display head.

use std::sync::Arc;

use crate::disp::{Screen, FB_STRIDE};
use crate::display::{Composed, Head, Renderer, Want};
use crate::re3::{FB_H, FB_W};
use crate::test_board::TestBoard;
use crate::vc1::{CUR_EP, CUR_XL, CUR_YL, DID_EP, SYSCTL_CURSOR, SYSCTL_CURSOR_DISPLAY, VID_EP};
use crate::{Gr2, Gr2Variant};
use iris_display::wgpu::{test_gpu::gpu, Gpu, Staging};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }
}

fn set16(b: &mut [u8], a: usize, v: u16) {
    b[a..a + 2].copy_from_slice(&v.to_be_bytes());
}

/// What a scene fixes; the rest is random.
#[derive(Clone, Copy, Default)]
struct Scene {
    seed: u64,
    /// The cursor's position registers and the video entry point, which
    /// says whether X carries the timing table's offset.
    cursor: Option<(u16, u16, u16)>,
    no_did_table: bool,
    /// One pixel mode and PD mode for every window ID, overlays off.
    only: Option<(u32, u32)>,
}

/// A board (not started) holding random planes and display tables.
fn board(sc: Scene) -> TestBoard<Gr2> {
    let g = TestBoard::new(Gr2::new(Gr2Variant::Xz, crate::status::MachineStatus::detached()));
    let mut rng = Rng(sc.seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    // SAFETY: no engine thread runs.
    unsafe { &mut (*g.re3.get()).vram }.iter_mut().for_each(|p| *p = rng.next());
    let r = g.regs();
    for xm in r.xmap.iter_mut() {
        xm.mode.iter_mut().for_each(|m| {
            *m = rng.next();
            if let Some((pix, pd)) = sc.only {
                *m = (*m & !(7 << 24 | 3 << 16 | 0xf << 20 | 3 << 5)) | pix << 24 | pd << 16;
            }
        });
        xm.clut.iter_mut().for_each(|c| *c = rng.next());
        xm.misc.iter_mut().for_each(|m| *m = rng.next() as u8);
    }
    for d in r.dac.iter_mut() {
        d.readmask = if sc.seed % 2 == 0 { 0xff } else { 0x3c };
        d.palette.iter_mut().for_each(|p| *p = rng.next() as u8);
    }
    let v = &mut r.vc1;
    if !sc.no_did_table {
        // Four line tables in turn: one run, a zero count, rising x at
        // random, and more runs than the compositor follows.
        set16(&mut v.regs, DID_EP, 0xb00);
        for y in 0..FB_H {
            set16(&mut v.sram, 0xb00 + y * 2, 0x7000 + 0x100 * (y as u16 % 4));
        }
        for (table, count) in [(0x7000, 1), (0x7100, 0), (0x7200, 6), (0x7300, 70)] {
            set16(&mut v.sram, table, count);
            let mut x = 0;
            for k in 0..count.max(1) as usize {
                set16(&mut v.sram, table + 2 + k * 2, (x << 5 | rng.next() & 31) as u16);
                x += 1 + rng.next() % if count == 6 { 300 } else { 18 };
            }
        }
    }
    if let Some((x, y, entry)) = sc.cursor {
        v.sysctl = SYSCTL_CURSOR | SYSCTL_CURSOR_DISPLAY;
        set16(&mut v.regs, VID_EP, entry);
        set16(&mut v.regs, CUR_EP, 0x100);
        set16(&mut v.regs, CUR_XL, x);
        set16(&mut v.regs, CUR_YL, y);
        v.sram[0x100..0x200].iter_mut().for_each(|b| *b = rng.next() as u8);
    }
    g
}

fn window(gpu: &Arc<Gpu>) -> Want {
    Want { readback: false, gpu: Some(gpu.clone()) }
}

/// A CPU frame's pixels as the GPU gives them: 0x00RRGGBB in rows of `FB_W`.
fn packed(px: &[u32]) -> Vec<u32> {
    let rows = px.chunks(FB_STRIDE).take(FB_H);
    rows.flat_map(|row| &row[..FB_W]).map(|p| (p & 0xff) << 16 | p & 0xff00 | p >> 16 & 0xff).collect()
}

fn cpu_frame(g: &Gr2, want: Want) -> Vec<u32> {
    let mut screen = Screen::new();
    assert!(matches!(g.compose(&mut screen, want), Composed::Frame), "composed on the CPU");
    assert_eq!((screen.width, screen.height), (FB_W, FB_H));
    packed(&screen.fb_rgb)
}

fn gpu_frame(g: &Gr2, gpu: &Arc<Gpu>) -> Vec<u32> {
    let frame = g.compose_on(gpu).expect("composed on the GPU");
    let bytes = Staging::default().read(gpu, &frame, &[(0, (FB_W * FB_H * 4) as u64)]).expect("read the frame");
    bytes.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect()
}

fn check(gpu: &Arc<Gpu>, name: &str, sc: Scene) {
    let g = board(sc);
    let (got, want) = (gpu_frame(&g, gpu), cpu_frame(&g, Want::default()));
    if let Some(i) = (0..want.len()).find(|&i| got[i] != want[i]) {
        panic!("{name}: ({}, {}) is {:#08x} on the GPU, {:#08x} on the CPU", i % FB_W, i / FB_W, got[i], want[i]);
    }
}

/// Every pixel the same: random planes through random mode words, colour
/// maps, gamma, read masks and window-ID tables, each pixel mode as each
/// kind of visual, and the cursor inside, over every edge and off.
#[test]
fn the_gpu_compose_matches_the_cpu_compose() {
    let Some(gpu) = gpu() else { return };
    for seed in 1..=4 {
        check(&gpu, &format!("seed {seed}"), Scene { seed, ..Default::default() });
    }
    check(&gpu, "no window-ID table", Scene { seed: 5, no_did_table: true, ..Default::default() });
    for pix in 0..8 {
        for pd in 0..4 {
            check(&gpu, &format!("pixel mode {pix}, PD mode {pd}"), Scene { seed: 6 + pix as u64, only: Some((pix, pd)), ..Default::default() });
        }
    }
    for (x, y, entry) in [(300, 200, 0), (550, 235, 0x800), (0, 0, 0), (1270, 1050, 0), (240, 1050, 0x800), (2000, 2000, 0)] {
        check(&gpu, &format!("cursor ({x}, {y}), entry {entry:#x}"), Scene { seed: 20, cursor: Some((x, y, entry)), ..Default::default() });
    }
}

/// The window's frames come from its GPU, unless that is a software driver.
#[test]
fn the_window_gets_gpu_frames_from_a_hardware_gpu() {
    let Some(gpu) = gpu() else { return };
    let g = board(Scene { seed: 1, ..Default::default() });
    match g.compose(&mut Screen::new(), window(&gpu)) {
        Composed::Gpu { width, height, .. } => {
            assert_ne!(gpu.caps.device_type, wgpu::DeviceType::Cpu);
            assert_eq!((width as usize, height as usize), (FB_W, FB_H));
        }
        Composed::Frame => assert_eq!(gpu.caps.device_type, wgpu::DeviceType::Cpu),
        _ => panic!("no frame"),
    }
}

/// A frame someone reads from memory, and every frame after the window's
/// device failed, comes from the CPU; another window's device is used.
#[test]
fn readers_and_a_lost_device_get_the_cpu_frame() {
    let (Some(first), Some(second)) = (gpu(), gpu()) else { return };
    let g = board(Scene { seed: 1, ..Default::default() });
    let want = gpu_frame(&g, &first);
    assert!(cpu_frame(&g, Want::readback()) == want);
    first.inject_device_loss("test");
    for _ in 0..2 {
        assert!(g.compose_on(&first).is_none());
        assert!(cpu_frame(&g, window(&first)) == want, "the lost device's frame");
    }
    assert!(gpu_frame(&g, &second) == want, "the next device's frame");
}

/// A window on `gpu`, counting the frames it is given there and in memory.
struct Window {
    gpu: Arc<Gpu>,
    shown: Arc<parking_lot::Mutex<(usize, usize)>>,
}

impl Renderer for Window {
    fn present(&mut self, _screen: &Screen, _bar: &[u32]) {
        self.shown.lock().1 += 1;
    }
    fn gpu(&self) -> Option<Arc<Gpu>> {
        Some(self.gpu.clone())
    }
    fn present_gpu_frame(&mut self, _frame: &wgpu::Buffer, _width: u32, _height: u32, _overlay: Option<&[u32]>, _bar: &[u32]) {
        self.shown.lock().0 += 1;
    }
}

/// A screenshot of an unchanged picture, and every frame while VNC watches,
/// are in memory though the window's frame was on the GPU.
#[test]
fn a_reader_gets_the_frame_the_window_has_on_the_gpu() {
    let Some(gpu) = gpu() else { return };
    let hardware = gpu.caps.device_type != wgpu::DeviceType::Cpu;
    let g = board(Scene { seed: 1, ..Default::default() });
    let shown = Arc::new(parking_lot::Mutex::new((0, 0)));
    *g.head.renderer_slot().lock() = Some(Box::new(Window { gpu, shown: shown.clone() }));
    let frame = || g.head.frame_now_as(&*g);
    let in_memory = || packed(&g.head.screen().lock().rgba);

    g.head.damage();
    frame();
    assert_eq!(*shown.lock(), if hardware { (1, 0) } else { (0, 1) }, "the window's frame");

    g.head.request_frame();
    frame();
    assert!(!g.head.frame_pending());
    assert!(in_memory() == cpu_frame(&g, Want::readback()), "the screenshot");

    g.head.set_capture(true);
    g.regs().dac[0].palette.reverse();
    g.head.damage();
    frame();
    assert!(in_memory() == cpu_frame(&g, Want::readback()), "the watched frame");
    g.head.set_capture(false);
    g.head.damage();
    frame();
    assert_eq!(shown.lock().0, if hardware { 2 } else { 0 }, "back on the GPU");
}
