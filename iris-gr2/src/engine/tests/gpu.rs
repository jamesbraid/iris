//! The GPU plumbing: a request opens a device or refuses (never a CPU fallback), a loss faults the
//! engine, and the raster stays on the CPU.
#![cfg(feature = "gpu")]

use std::ffi::CStr;
use std::ptr::null;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use sgi_engine::ffi::*;
use sgi_engine::inject::Point;
use sgi_engine::{BoardEngine, Event, GpuLoss};
use crate::engine::engine::{Config, Gr2Engine};
use crate::variant::Gr2Variant;
use crate::engine::ffi::*;
use iris_display::wgpu::{Gpu, GpuOptions};
use crate::engine::support::cabi::{config, host};
use crate::engine::support::Ram;

use crate::engine::support;

const LOST: &str = "NVIDIA GeForce RTX 4090: wgpu device lost (Unknown): gone";

/// A device that reports into `loss`, or none on a host without an adapter (`IRIS_TEST_GPU=require` makes that a failure).
fn adapter(loss: &Arc<GpuLoss>) -> Option<Arc<Gpu>> {
    match Gpu::new(&GpuOptions::default(), loss.callback()) {
        Ok(g) => Some(g),
        Err(e) => {
            assert!(!iris_env::test_gpu_required(), "no GPU: {e}");
            eprintln!("skipped: {e}");
            None
        }
    }
}

#[test]
fn a_gpu_that_will_not_open_refuses_construction() {
    let mut c = config(1, IRIS_ENGINE_GPU_AUTO);
    let backend = c"nonesuch";
    c.common.gpu_backend = backend.as_ptr();
    assert!(unsafe { sgi_gr2_new(&c, &host()) }.is_null());
}

#[test]
fn the_gpu_raster_is_refused_with_or_without_a_gpu() {
    let mut cfg = Config::new(Gr2Variant::Xz.probe());
    cfg.raster_gpu = true;
    assert!(Gr2Engine::new(cfg, Ram, None).err().unwrap().contains("needs a GPU"));
    let Some(gpu) = adapter(&GpuLoss::new()) else { return };
    let mut cfg = Config::new(Gr2Variant::Xz.probe());
    (cfg.gpu, cfg.raster_gpu) = (Some(gpu), true);
    assert!(Gr2Engine::new(cfg, Ram, None).err().unwrap().contains("not run on the GPU yet"));
}

/// A loss, reported on any thread, posts `GpuLost` with the adapter's text, faults the engine and wakes the shell.
#[test]
fn a_gpu_loss_posts_gpu_lost_faults_the_engine_and_wakes_the_shell() {
    let woken = Arc::new(AtomicU32::new(0));
    let w = woken.clone();
    let mut e = Gr2Engine::new(Config::new(Gr2Variant::Xz.probe()), Ram, Some(Box::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    })))
    .unwrap();
    let loss = GpuLoss::new();
    loss.attach(e.gpu_lost_handler());
    let lost = loss.callback();
    std::thread::spawn(move || lost(LOST)).join().unwrap();
    assert!(woken.load(Ordering::SeqCst) >= 1, "the shell was told without a call into the engine");
    let mut seen = Vec::new();
    e.drain_events(&mut seen, usize::MAX);
    assert!(seen.contains(&Event::GpuLost(LOST.into())), "{seen:?}");
    assert_eq!(seen.iter().filter(|x| matches!(x, Event::DeviceFault(_))).count(), 1, "{seen:?}");
    assert!(e.fault().unwrap().contains("RTX 4090"));
}

/// An engine given a shell's device (`new_on`) faults when that device fails, through the C ABI.
#[test]
fn a_device_the_shell_lends_faults_the_engine_when_it_fails() {
    let loss = GpuLoss::new();
    let Some(gpu) = adapter(&loss) else { return };
    let h = unsafe { new_on(&config(1, IRIS_ENGINE_GPU_NONE), &host(), gpu.share(), loss) };
    assert!(!h.is_null());
    assert!(unsafe { iris_engine_fault(h) }.is_null());
    gpu.fail("wgpu device lost (test): injected");
    let why = unsafe { iris_engine_fault(h) };
    assert!(!why.is_null() && unsafe { CStr::from_ptr(why) }.to_string_lossy().contains("injected"));
    unsafe { iris_engine_free(h) };
}

/// `sgi_gr2_new` opens the GPU the configuration asks for, holds it, and faults the engine when it fails.
#[test]
fn a_gpu_the_constructor_opens_is_held_and_its_loss_faults_the_engine() {
    if adapter(&GpuLoss::new()).is_none() {
        return;
    }
    let h = unsafe { sgi_gr2_new(&config(1, IRIS_ENGINE_GPU_AUTO), &host()) };
    assert!(!h.is_null());
    let mut held = None;
    unsafe {
        call::<Gr2Engine<CMem>, _>(h, Point::Flags, 0, |e| {
            held = e.gpu().cloned();
            0
        })
    };
    let gpu = held.expect("the engine holds the GPU it opened");
    assert!(unsafe { iris_engine_fault(h) }.is_null());
    gpu.fail("wgpu device lost (test): injected");
    let why = unsafe { iris_engine_fault(h) };
    assert!(!why.is_null() && unsafe { CStr::from_ptr(why) }.to_string_lossy().contains("injected"));
    unsafe { iris_engine_free(h) };
}
