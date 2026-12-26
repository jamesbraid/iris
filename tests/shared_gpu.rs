//! A Newport, an IMPACT and a VPro on one GPU device.
#![cfg(feature = "wgpu")]
// wgpu's types nest deeper than the default when Send is worked out.
#![recursion_limit = "256"]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use iris::dev::mgras::{Mgras, MGRAS_SLOT_GFX_BASE};
use iris::dev::ng1::rex3::{frame::ResidentDisplayMode, Rex3};
use iris::dev::ng1::testing::{configure_board_display, on_large_stack};
use iris::dev::odyssey::Odyssey;
use iris::disp::Screen;
use iris::display::Renderer;
use iris::gfx_display::{GfxDisplay, GraphicsBoard};
use iris::ip30::widget_small_base;
use iris::irq::{InterruptController, IrqLine};
use iris::status::MachineStatus;
use iris::traits::{BusDevice, Device, BUS_BUSY, BUS_OK};
use iris::wgpu::{gate::RasterBoard, test_gpu, Gpu};

const LIMIT: Duration = Duration::from_secs(60);

struct NoInterrupts;
impl InterruptController for NoInterrupts {
    fn set_line(&self, _line: u32, _level: bool) {}
}

struct NoMemory;
impl BusDevice for NoMemory {}

/// Counts the frames a board hands over on the shared device.
struct Frames {
    gpu: Arc<Gpu>,
    count: Arc<AtomicUsize>,
}

impl Renderer for Frames {
    fn present(&mut self, _screen: &Screen, _bar: &[u32]) {}
    fn gpu(&self) -> Option<Arc<Gpu>> {
        Some(self.gpu.clone())
    }
    fn present_gpu_frame(&mut self, _frame: &wgpu::Buffer, _width: u32, _height: u32, _overlay: Option<&[u32]>, _bar: &[u32]) {
        self.count.fetch_add(1, Ordering::Release);
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < LIMIT, "{what}: not within {LIMIT:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

const VPRO_WIDGET: u8 = 11;

/// Load `words` into the VPro's display registers from `index` on.
fn vpro_display(vpro: &Odyssey, index: u32, words: &[u32]) {
    let header = 0x3000_0000 | index << 14 | words.len() as u32;
    for &word in std::iter::once(&header).chain(words) {
        wait("VPro register write", || match vpro.write32(widget_small_base(VPRO_WIDGET) + 0x40_0000, word) {
            BUS_OK => true,
            status => {
                assert_eq!(status, BUS_BUSY);
                false
            }
        });
    }
}

/// A VPro on `gpu` scanning out 1280x1024 as its X server sets it up, every gamma entry one colour.
fn vpro(gpu: &Arc<Gpu>, status: &Arc<MachineStatus>) -> Arc<Odyssey> {
    let vpro = Odyssey::new(VPRO_WIDGET, "v12", Arc::new(NoInterrupts), Arc::new(NoMemory), status.clone(), (2, 32), Some(gpu.clone())).expect("a VPro");
    vpro_display(&vpro, 0x1a00, &[0x80 << 22 | 0x40 << 12 | 0x20 << 2; 0x600]);
    vpro_display(&vpro, 0x2900, &[0x0096_55a6]);
    vpro_display(&vpro, 0x2800, &[0x14_2000, 0x2000, 1280, 1024]);
    vpro_display(&vpro, 0x2807, &[80]);
    vpro_display(&vpro, 0x2809, &[3]);
    vpro
}

fn newport(gpu: &Arc<Gpu>, status: &Arc<MachineStatus>) -> Arc<Rex3> {
    let mut rex = Rex3::new(status.clone());
    configure_board_display(&rex);
    rex.activate_resident_gpu_for_runtime(gpu.clone(), ResidentDisplayMode::DirectWgpu).expect("a Newport");
    Arc::new(rex)
}

/// An IMPACT on `gpu` showing colour map entry 0 all over.
fn impact(gpu: &Arc<Gpu>, status: &Arc<MachineStatus>) -> Arc<Mgras> {
    let impact = Mgras::with_raster(GraphicsBoard::HighImpact, std::array::from_fn(|_| IrqLine::unconnected()), status.clone(), Some(gpu.clone())).expect("an IMPACT");
    // Colour map 0's palette port, three bytes a store.
    assert_eq!(impact.write32(MGRAS_SLOT_GFX_BASE as u64 + 0x6_1118, 0x8040_2000), BUS_OK);
    impact
}

/// Losing the device closes every board on it, each telling its machine, not only the one whose
/// work met the loss first.
#[test]
fn a_lost_shared_gpu_closes_every_board() {
    let Some(gpu) = test_gpu::for_boards(&[RasterBoard::Newport, RasterBoard::Impact, RasterBoard::Vpro]) else { return };
    on_large_stack(move || {
        let status = MachineStatus::detached();
        let (newport, impact, vpro) = (newport(&gpu, &status), impact(&gpu, &status), vpro(&gpu, &status));
        // Dropping a board stops it, which waits for good on a display thread that panicked: a
        // failure leaves the boards running so the test can end.
        std::mem::forget((newport.clone(), impact.clone(), vpro.clone()));
        let (tx, rx) = mpsc::channel();
        newport.set_fatal_sender(tx.clone());
        impact.set_fatal_sender(tx.clone());
        vpro.set_fatal_sender(tx);

        let displays: [Arc<dyn GfxDisplay>; 3] = [newport.clone(), impact.clone(), vpro.display()];
        let counts: [Arc<AtomicUsize>; 3] = Default::default();
        for (display, count) in displays.iter().zip(&counts) {
            assert!(Arc::ptr_eq(&display.gpu().expect("a board on the GPU"), &gpu));
            *display.renderer_slot().lock() = Some(Box::new(Frames { gpu: gpu.clone(), count: count.clone() }));
        }
        newport.start();
        impact.start_display();
        vpro.start();
        wait("a frame from every board", || counts.iter().all(|c| c.load(Ordering::Acquire) > 0));
        assert!(rx.try_recv().is_err(), "no board has failed yet");
        assert_eq!(impact.read32(MGRAS_SLOT_GFX_BASE as u64).status, BUS_OK);

        gpu.device.destroy();
        let mut told = BTreeSet::new();
        wait("every board's fault", || {
            displays.iter().for_each(|d| d.request_frame());
            told.extend(rx.try_iter().map(|fault| fault.source));
            told.len() == 3
        });
        assert_ne!(impact.read32(MGRAS_SLOT_GFX_BASE as u64).status, BUS_OK);
        assert_ne!(vpro.read32(widget_small_base(VPRO_WIDGET)).status, BUS_OK);
        newport.stop();
        impact.stop_display();
        vpro.stop();
    });
}

/// Every board refuses a device below the limits its kernels need with an error, and its caller
/// can then have it on the CPU raster.
#[test]
fn a_shared_gpu_below_the_default_limits_is_refused() {
    let Some(mut gpu) = test_gpu::for_boards(&[RasterBoard::Newport, RasterBoard::Impact, RasterBoard::Vpro]) else { return };
    Arc::get_mut(&mut gpu).expect("the only owner").caps.below_default = Some("max_bind_groups 2 < 4".into());
    on_large_stack(move || {
        let status = MachineStatus::detached();
        let mut rex = Rex3::new(status.clone());
        let newport = rex.activate_resident_gpu_for_runtime(gpu.clone(), ResidentDisplayMode::DirectWgpu).map_err(|e| e.to_string());
        assert!(rex.gpu().is_none(), "the Newport keeps its CPU raster");
        let impact = |gpu| Mgras::with_raster(GraphicsBoard::HighImpact, std::array::from_fn(|_| IrqLine::unconnected()), status.clone(), gpu);
        let vpro = |gpu| Odyssey::new(VPRO_WIDGET, "v12", Arc::new(NoInterrupts), Arc::new(NoMemory), status.clone(), (2, 32), gpu);
        for (board, refused) in [("Newport", newport), ("IMPACT", impact(Some(gpu.clone())).map(drop)), ("VPro", vpro(Some(gpu.clone())).map(drop))] {
            let error = refused.expect_err(board);
            assert!(error.contains(board) && error.contains("max_bind_groups 2 < 4"), "{error}");
        }
        assert!(impact(None).is_ok() && vpro(None).is_ok());
    });
}
