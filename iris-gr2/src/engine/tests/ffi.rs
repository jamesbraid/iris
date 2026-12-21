//! The C ABI, driven the way a C shell would: a store and a read, the read port in a batch, a picture,
//! and the constructor's refusals.

use std::ffi::{c_int, c_void};
use std::ptr::{null, null_mut};

use sgi_engine::ffi::*;
use crate::hq2;
use crate::engine::ffi::*;
use crate::engine::support::cabi::{config, host, new};

use crate::engine::support;

fn wr(h: *mut IrisEngine, off: u32, val: u64) {
    for _ in 0..1000 {
        match unsafe { iris_engine_write(h, off, 32, val) } {
            IRIS_ENGINE_OK => return,
            IRIS_ENGINE_BUSY => {
                let mut i = IrisEngineIdle::default();
                unsafe { iris_engine_wait_idle(h, 0, 1_000_000, &mut i) };
            }
            other => panic!("write {off:#x}: {other}"),
        }
    }
    panic!("write {off:#x} stayed busy");
}

fn rd(h: *mut IrisEngine, off: u32, bits: u32) -> u64 {
    for _ in 0..1000 {
        let mut v = 0u64;
        match unsafe { iris_engine_read(h, off, bits, &mut v) } {
            IRIS_ENGINE_OK => return v,
            IRIS_ENGINE_BUSY => {
                let mut i = IrisEngineIdle::default();
                unsafe { iris_engine_wait_idle(h, 0, 1_000_000, &mut i) };
            }
            other => panic!("read {off:#x}: {other}"),
        }
    }
    panic!("read {off:#x} stayed busy");
}

#[test]
fn the_constructor_refuses_what_the_board_does_not_do() {
    let h = host();
    assert!(unsafe { sgi_gr2_new(&config(0, IRIS_ENGINE_GPU_NONE), &h) }.is_null(), "inline");
    #[cfg(not(feature = "gpu"))]
    assert!(unsafe { sgi_gr2_new(&config(1, IRIS_ENGINE_GPU_AUTO), &h) }.is_null(), "a GPU unit");
    let mut c = config(1, IRIS_ENGINE_GPU_NONE);
    c.ges = 3;
    assert!(unsafe { sgi_gr2_new(&c, &h) }.is_null(), "three geometry engines");
    c = config(1, IRIS_ENGINE_GPU_NONE);
    c.aux_window = 3;
    assert!(unsafe { sgi_gr2_new(&c, &h) }.is_null(), "an unknown window kind");
    for raster_gpu in [1, 2] {
        c = config(1, IRIS_ENGINE_GPU_NONE);
        c.raster_gpu = raster_gpu;
        assert!(unsafe { sgi_gr2_new(&c, &h) }.is_null(), "raster_gpu {raster_gpu}");
    }
    let mut mem = [0u64; 4];
    c = config(1, IRIS_ENGINE_GPU_NONE);
    c.common.lent_ptr = mem.as_mut_ptr().cast();
    c.common.lent_len = 32;
    assert!(unsafe { sgi_gr2_new(&c, &h) }.is_null(), "lent memory");
    assert!(unsafe { sgi_gr2_new(null(), &h) }.is_null());
}

#[test]
fn a_store_a_read_and_a_picture_through_the_c_abi() {
    let h = new();
    assert_eq!(rd(h, 0x6c000, 8), 0xdd, "the configured port");
    wr(h, 0x6a070, 0);
    wr(h, 0x6a078, 0);
    for (index, v) in [(hq2::PUC_INIT, 1), (hq2::PUC_COLOR, 0), (hq2::PUC_RECTI2D, 0), (hq2::PUC_DATA, 0), (hq2::PUC_DATA, 1279), (hq2::PUC_DATA, 1023)] {
        wr(h, 0x40000 + 4 * index, v);
    }
    let mut px = vec![0u32; 1280 * 1024];
    let (mut w, mut hgt) = (0u32, 0u32);
    assert_eq!(unsafe { iris_engine_scanout(h, 0, px.as_mut_ptr(), px.len(), &mut w, &mut hgt) }, IRIS_ENGINE_OK);
    assert_eq!((w, hgt), (1280, 1024));
    assert_eq!(unsafe { iris_engine_heads(h) }, 1);
    let mut small = [0u32; 4];
    assert_eq!(unsafe { iris_engine_scanout(h, 0, small.as_mut_ptr(), small.len(), &mut w, &mut hgt) }, IRIS_ENGINE_ERROR, "a buffer too small");
    unsafe { iris_engine_free(h) };
}

#[test]
fn the_read_port_comes_out_in_a_batch_through_the_c_abi() {
    let h = new();
    // A context-save request makes the HQ2 queue an image on the read port.
    for id in [0x74, 0xe8] {
        wr(h, 0x40000 + 4 * hq2::GE_CTX_SWITCH, id);
        wr(h, 0x40000 + 4 * hq2::PUC_DATA, 0);
        wr(h, 0x40000 + 4 * hq2::PUC_DATA, 0);
    }
    wr(h, 0x40000 + 4 * hq2::GE_DUMP_CTX, 0);
    let mut words = [0u32; 8];
    let mut got = 0;
    for _ in 0..1000 {
        got += unsafe { iris_engine_pull_words(h, 0x6a068, words.as_mut_ptr().add(got), words.len() - got) };
        if got == words.len() {
            break;
        }
        let mut i = IrisEngineIdle::default();
        unsafe { iris_engine_wait_idle(h, 0, 1_000_000, &mut i) };
    }
    assert_eq!(got, words.len());
    assert_eq!(words[0], 0x474c_4358, "the image header");
    assert_eq!(unsafe { iris_engine_pull_words(h, 0x6c000, words.as_mut_ptr(), 1) }, 0, "not a read port");
    unsafe { iris_engine_free(h) };
}

#[test]
fn the_cursor_entry_reports_the_vc1() {
    let h = new();
    let (mut x, mut y) = (0i32, 0i32);
    assert_eq!(unsafe { sgi_gr2_cursor_position(h, &mut x, &mut y) }, 0);
    wr(h, 0x6c040 + 0x18, 0x30);
    assert_eq!(unsafe { sgi_gr2_cursor_position(h, &mut x, &mut y) }, 1);
    assert_eq!(unsafe { sgi_gr2_cursor_position(h, null_mut(), &mut y) }, 0);
    unsafe { iris_engine_free(h) };
}

#[test]
fn the_damage_and_row_entries_name_and_compose_the_drawn_rows() {
    let h = new();
    let (mut runs, mut n) = ([0u32; 8], 0usize);
    assert_eq!(unsafe { sgi_gr2_take_damage(h, runs.as_mut_ptr(), 4, &mut n) }, IRIS_ENGINE_OK);
    assert_eq!((n, runs[..2].to_vec()), (1, vec![0, 1024]), "the first look is the whole picture");
    assert_eq!(unsafe { sgi_gr2_take_damage(h, null_mut(), 4, &mut n) }, IRIS_ENGINE_ERROR);
    // Three rectangles far apart, a cap of two runs: the two nearest are joined.
    wr(h, 0x6a070, 0);
    wr(h, 0x6a078, 0);
    wr(h, 0x40000 + 4 * hq2::PUC_INIT, 1);
    for y in [100, 120, 800] {
        for (index, v) in [(hq2::PUC_COLOR, 5), (hq2::PUC_RECTI2D, 0), (hq2::PUC_DATA, y), (hq2::PUC_DATA, 9), (hq2::PUC_DATA, y)] {
            wr(h, 0x40000 + 4 * index, v);
        }
    }
    let mut i = IrisEngineIdle::default();
    unsafe { iris_engine_wait_idle(h, 0, 1_000_000_000, &mut i) };
    assert_eq!(unsafe { sgi_gr2_take_damage(h, runs.as_mut_ptr(), 2, &mut n) }, IRIS_ENGINE_OK);
    assert_eq!((n, runs[..4].to_vec()), (2, vec![223, 224, 903, 924]));
    let mut px = vec![0xdead_beefu32; 1280 * 1024];
    let (mut w, mut hgt) = (0u32, 0u32);
    assert_eq!(unsafe { sgi_gr2_scanout_rows(h, 223, 224, px.as_mut_ptr(), px.len(), &mut w, &mut hgt) }, IRIS_ENGINE_OK);
    assert_eq!((w, hgt), (1280, 1024));
    assert!(px[223 * 1280..224 * 1280].iter().all(|&p| p != 0xdead_beef) && px[..223 * 1280].iter().all(|&p| p == 0xdead_beef));
    let mut small = [0u32; 4];
    assert_eq!(unsafe { sgi_gr2_scanout_rows(h, 0, 1, small.as_mut_ptr(), small.len(), &mut w, &mut hgt) }, IRIS_ENGINE_ERROR, "a buffer too small");
    assert_eq!((w, hgt), (1280, 1024), "which still says the size");
    unsafe { iris_engine_free(h) };
}

/// What the notify callback does once armed: say the call is under way, then hold it until released.
struct Gate {
    armed: std::sync::atomic::AtomicBool,
    started: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

unsafe extern "C" fn hold(user: *mut c_void) {
    let g = unsafe { &*(user as *const Gate) };
    if g.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
        g.started.lock().unwrap().send(()).unwrap();
        // A timeout lets the call finish, so the test fails on its assertions, not by aborting here.
        let _ = g.release.lock().unwrap().recv_timeout(std::time::Duration::from_secs(20));
    }
}

struct Raw<T>(*mut T);
unsafe impl<T> Send for Raw<T> {}

#[test]
fn the_composer_runs_beside_an_engine_call_and_neither_is_refused() {
    let (started_tx, started) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let gate = Gate { armed: false.into(), started: started_tx.into(), release: release_rx.into() };
    let mut host = host();
    host.user = &gate as *const Gate as *mut c_void;
    host.notify = Some(hold);
    let h = unsafe { sgi_gr2_new(&config(1, IRIS_ENGINE_GPU_NONE), &host) };
    assert!(!h.is_null());
    wr(h, 0x6a070, 0);
    wr(h, 0x6a078, 0);
    for (index, v) in [(hq2::PUC_INIT, 1), (hq2::PUC_COLOR, 5), (hq2::PUC_RECTI2D, 0), (hq2::PUC_DATA, 0), (hq2::PUC_DATA, 9), (hq2::PUC_DATA, 100)] {
        wr(h, 0x40000 + 4 * index, v);
    }
    let mut i = IrisEngineIdle::default();
    unsafe { iris_engine_wait_idle(h, 0, 1_000_000_000, &mut i) };
    let c = unsafe { sgi_gr2_composer_new(h) };
    assert!(!c.is_null());
    let (ph, pc) = (Raw(h), Raw(c));
    std::thread::scope(|s| {
        let side = s.spawn(move || {
            let (h, c) = (ph, pc);
            started.recv_timeout(std::time::Duration::from_secs(20)).expect("the engine call started");
            // The engine is in a call: its own entries are refused, the composer's are not.
            let mut v = 0u64;
            assert_eq!(unsafe { iris_engine_read(h.0, 0x6c000, 8, &mut v) }, IRIS_ENGINE_FAULT, "the call is under way");
            let (mut runs, mut n) = ([0u32; 8], 0usize);
            assert_eq!(unsafe { sgi_gr2_composer_take_damage(c.0, runs.as_mut_ptr(), 4, &mut n) }, IRIS_ENGINE_OK);
            assert_eq!((n, runs[..2].to_vec()), (1, vec![0, 1024]), "the first look is the whole picture");
            let mut px = vec![0u32; 1280 * 1024];
            let (mut w, mut hgt) = (0u32, 0u32);
            assert_eq!(unsafe { sgi_gr2_composer_scanout_rows(c.0, 0, 1024, px.as_mut_ptr(), px.len(), &mut w, &mut hgt) }, IRIS_ENGINE_OK);
            assert_eq!((w, hgt), (1280, 1024));
            release.send(()).unwrap();
            px
        });
        gate.armed.store(true, std::sync::atomic::Ordering::SeqCst);
        // A word to a port nothing has: the engine posts a note, and its notify hook holds this call.
        assert_eq!(unsafe { iris_engine_push_words(h, 0x1234, [0u32].as_ptr(), 1) }, 0);
        let px = side.join().unwrap();
        // The composer's rows are the engine's.
        let mut theirs = vec![0u32; 1280 * 1024];
        let (mut w, mut hgt) = (0u32, 0u32);
        assert_eq!(unsafe { iris_engine_scanout(h, 0, theirs.as_mut_ptr(), theirs.len(), &mut w, &mut hgt) }, IRIS_ENGINE_OK);
        assert!(px == theirs);
    });
    assert_eq!(unsafe { iris_engine_read(h, 0x6c000, 8, &mut 0) }, IRIS_ENGINE_OK, "the refused call did not fault the engine");
    let mut small = [0u32; 4];
    let (mut w, mut hgt) = (0u32, 0u32);
    assert_eq!(unsafe { sgi_gr2_composer_scanout_rows(c, 0, 1, small.as_mut_ptr(), small.len(), &mut w, &mut hgt) }, IRIS_ENGINE_ERROR, "a buffer too small");
    assert_eq!((w, hgt), (1280, 1024), "which still says the size");
    assert_eq!(unsafe { sgi_gr2_composer_take_damage(null_mut(), null_mut(), 0, null_mut()) }, IRIS_ENGINE_ERROR);
    unsafe { sgi_gr2_composer_free(c) };
    unsafe { sgi_gr2_composer_free(null_mut()) };
    unsafe { iris_engine_free(h) };
}
