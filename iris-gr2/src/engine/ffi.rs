//! The C ABI of the GR2 engine: its constructor and the entries that name its own types. Everything else
//! is `sgi_engine::ffi`. `include/sgi_gr2.h` is the header, written by hand; `tools/check-header` compares
//! it with cbindgen's.

use std::ffi::c_int;
use std::ptr::null_mut;
#[cfg(feature = "gpu")]
use std::sync::Arc;

use sgi_engine::ffi::{build, call, host_parts, read_config, CMem, IrisEngine, IrisEngineConfig, IrisEngineHost, IRIS_ENGINE_ERROR, IRIS_ENGINE_FAULT, IRIS_ENGINE_OK};
use sgi_engine::{BoardEngine, Fault};
#[cfg(feature = "gpu")]
use sgi_engine::GpuLoss;
use sgi_engine::inject::Point;

use super::engine::{Composer, Config, Gr2Engine};
use crate::board::AuxWindow;
use crate::board::Gr2Probe;
#[cfg(feature = "gpu")]
use iris_display::wgpu::{Gpu, GpuOptions};
#[cfg(feature = "gpu")]
use crate::SharedGpu;

/// Bit 0 of the engine's `irq_levels`: the HQ2 FIFO level, GIO interrupt line 0. Up while the command
/// FIFO's count is at or above the programmed full threshold.
pub const IRIS_GR2_IRQ_FIFO: u64 = 1;

/// The GR2 configuration: the shared part, then the board's.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct IrisGr2Config {
    pub common: IrisEngineConfig,
    /// Geometry engines fitted: 1, 2, 4 or 8.
    pub ges: u32,
    /// What the four board configuration ports (+0x6c000 to +0x6c00c) read as.
    pub ports: [u32; 4],
    /// The HQ2 revision in the status word and in `hq_gepc`.
    pub hq_rev: u32,
    /// The window at +0x6c1c0: 0 not decoded (an Indigo), 1 iris's own word, 2 sixteen byte cells.
    pub aux_window: u32,
    /// The RE3 span JIT: -1 the default, 0 off, 1 compile on first use, 2 compile in the background.
    pub jit: i32,
    /// The RE3 raster on the GPU: 0 on the CPU, 1 on the GPU (needs `common.gpu`). Not built yet: 1 is refused.
    pub raster_gpu: u32,
}

/// Start an engine. NULL if the arguments are wrong or the engine cannot be built.
///
/// # Safety
/// `cfg` and `host` point to valid structures; the callbacks and `host->user` stay valid until
/// `iris_engine_free`.
#[no_mangle]
pub unsafe extern "C" fn sgi_gr2_new(cfg: *const IrisGr2Config, host: *const IrisEngineHost) -> *mut IrisEngine {
    unsafe { new_with(cfg, host, None) }
}

/// As `sgi_gr2_new`, on the Rust shell's own GPU device. `loss` is the target of that device's loss
/// callback; the configuration's `gpu` request is not read.
///
/// # Safety
/// As `sgi_gr2_new`.
#[cfg(feature = "gpu")]
pub unsafe fn new_on(cfg: *const IrisGr2Config, host: *const IrisEngineHost, gpu: SharedGpu, loss: Arc<GpuLoss>) -> *mut IrisEngine {
    unsafe { new_with(cfg, host, Some((gpu, loss))) }
}

#[cfg(feature = "gpu")]
type Given = (SharedGpu, Arc<GpuLoss>);
#[cfg(not(feature = "gpu"))]
type Given = std::convert::Infallible;

unsafe fn new_with(cfg: *const IrisGr2Config, host: *const IrisEngineHost, given: Option<Given>) -> *mut IrisEngine {
    build(|| {
        let c = unsafe { read_config(cfg) }?;
        let (mem, notify) = unsafe { host_parts(host) }?;
        if !c.common.threaded() {
            log::error!("sgi_gr2_new: the HQ2 and RE3 run on threads of their own: mode must be threaded");
            return None;
        }
        if c.common.lent_len != 0 {
            log::error!("sgi_gr2_new: GR2 has its own memory and takes none lent");
            return None;
        }
        if c.raster_gpu > 1 {
            log::error!("sgi_gr2_new: raster_gpu {}", c.raster_gpu);
            return None;
        }
        let aux_window = match c.aux_window {
            0 => AuxWindow::None,
            1 => AuxWindow::Legacy,
            2 => AuxWindow::Bytes,
            n => {
                log::error!("sgi_gr2_new: aux_window {n}");
                return None;
            }
        };
        let mut config = Config::new(Gr2Probe { ges: c.ges, ports: c.ports, hq_rev: c.hq_rev, aux_window });
        config.jit = c.jit;
        #[cfg(feature = "gpu")]
        let loss = {
            let (gpu, loss) = match given {
                Some((gpu, loss)) => (Some(gpu), loss),
                None => {
                    let loss = GpuLoss::new();
                    let gpu = match unsafe { c.common.gpu_request() } {
                        None => None,
                        Some((backend, software)) => match Gpu::new(&GpuOptions { backend, software, ..Default::default() }, loss.callback()) {
                            Ok(g) => Some(g),
                            Err(e) => {
                                log::error!("sgi_gr2_new: GPU: {e}");
                                return None;
                            }
                        },
                    };
                    (gpu, loss)
                }
            };
            config.gpu = gpu;
            config.raster_gpu = c.raster_gpu != 0;
            loss
        };
        #[cfg(not(feature = "gpu"))]
        if given.is_some() || c.raster_gpu != 0 || unsafe { c.common.gpu_request() }.is_some() {
            log::error!("sgi_gr2_new: this engine is built without GPU support");
            return None;
        }
        match Gr2Engine::new(config, mem, notify) {
            Ok(engine) => {
                #[cfg(feature = "gpu")]
                loss.attach(engine.gpu_lost_handler());
                Some(engine)
            }
            Err(e) => {
                log::error!("sgi_gr2_new: {e}");
                None
            }
        }
    })
}

/// The hardware cursor as the VC1's registers hold it: the glyph's top-left pixel in screen pixels from
/// the top left in `*x` and `*y`, set whether or not it is shown, and the return is 1 when it is shown, 0
/// when not or for a NULL output.
///
/// # Safety
/// `h` is a live GR2 handle; `x` and `y` point to `int32_t`.
#[no_mangle]
pub unsafe extern "C" fn sgi_gr2_cursor_position(h: *mut IrisEngine, x: *mut i32, y: *mut i32) -> c_int {
    unsafe {
        call::<Gr2Engine<CMem>, _>(h, Point::Flags, 0, |e| {
            if x.is_null() || y.is_null() {
                return 0;
            }
            let (cx, cy, shown) = e.cursor_position();
            (*x, *y) = (cx, cy);
            shown as c_int
        })
    }
}

/// `found` into `runs` (`2 * cap` words) and `n`, the nearest runs joined past `cap`.
unsafe fn put_runs(mut found: Vec<(u32, u32)>, cap: usize, runs: *mut u32, n: *mut usize) -> c_int {
    while found.len() > cap {
        // Join the two runs with the least between them.
        let at = (1..found.len()).min_by_key(|&i| found[i].0 - found[i - 1].1).unwrap_or(1);
        found[at - 1].1 = found[at].1;
        found.remove(at);
    }
    for (i, (first, end)) in found.iter().enumerate() {
        unsafe {
            *runs.add(2 * i) = *first;
            *runs.add(2 * i + 1) = *end;
        }
    }
    unsafe { *n = found.len() };
    IRIS_ENGINE_OK
}

/// The size a row compose answered into `w` and `hgt`; ERROR when `cap` words do not hold the picture.
unsafe fn put_size(size: Result<(u32, u32), Fault>, cap: usize, w: *mut u32, hgt: *mut u32) -> c_int {
    let Ok((fw, fh)) = size else { return IRIS_ENGINE_FAULT };
    unsafe { (*w, *hgt) = (fw, fh) };
    if fw as usize * fh as usize > cap {
        return IRIS_ENGINE_ERROR;
    }
    IRIS_ENGINE_OK
}

/// See `sgi_gr2_take_damage` in the C header.
///
/// # Safety
/// `h` is a live GR2 handle, `runs` points to `2 * cap` words and `n` to a `size_t`.
#[no_mangle]
pub unsafe extern "C" fn sgi_gr2_take_damage(h: *mut IrisEngine, runs: *mut u32, cap: usize, n: *mut usize) -> c_int {
    unsafe {
        call::<Gr2Engine<CMem>, _>(h, Point::Pixel, IRIS_ENGINE_FAULT, |e| {
            if n.is_null() || cap == 0 || runs.is_null() {
                return IRIS_ENGINE_ERROR;
            }
            if e.fault().is_some() {
                return IRIS_ENGINE_FAULT;
            }
            put_runs(e.take_damage(), cap, runs, n)
        })
    }
}

/// See `sgi_gr2_scanout_rows` in the C header.
///
/// # Safety
/// `h` is a live GR2 handle, `buf` points to `cap` words and `w` and `hgt` to `uint32_t`.
#[no_mangle]
pub unsafe extern "C" fn sgi_gr2_scanout_rows(h: *mut IrisEngine, first: u32, end: u32, buf: *mut u32, cap: usize, w: *mut u32, hgt: *mut u32) -> c_int {
    unsafe {
        call::<Gr2Engine<CMem>, _>(h, Point::Pixel, IRIS_ENGINE_FAULT, |e| {
            if w.is_null() || hgt.is_null() || (buf.is_null() && cap != 0) {
                return IRIS_ENGINE_ERROR;
            }
            let out = if cap == 0 { &mut [][..] } else { std::slice::from_raw_parts_mut(buf, cap) };
            put_size(e.scanout_rows(first, end, out), cap, w, hgt)
        })
    }
}

/// A compose handle (`Gr2Engine::composer`) for the entries below, which may run while other calls use `h`:
/// they take no part in the engine's one-call-at-a-time guard. Freed with `sgi_gr2_composer_free`.
pub struct IrisGr2Composer(Composer);

/// # Safety
/// `h` is a live GR2 handle.
#[no_mangle]
pub unsafe extern "C" fn sgi_gr2_composer_new(h: *mut IrisEngine) -> *mut IrisGr2Composer {
    unsafe { call::<Gr2Engine<CMem>, _>(h, Point::Pixel, null_mut(), |e| Box::into_raw(Box::new(IrisGr2Composer(e.composer())))) }
}

/// As `sgi_gr2_take_damage`, on `c`; rows an earlier take named and `sgi_gr2_composer_scanout_rows` has not
/// composed are named again.
///
/// # Safety
/// `c` is a live composer, used by one thread at a time; `runs` and `n` as for `sgi_gr2_take_damage`.
#[no_mangle]
pub unsafe extern "C" fn sgi_gr2_composer_take_damage(c: *mut IrisGr2Composer, runs: *mut u32, cap: usize, n: *mut usize) -> c_int {
    if c.is_null() || n.is_null() || cap == 0 || runs.is_null() {
        return IRIS_ENGINE_ERROR;
    }
    match unsafe { &mut *c }.0.take_damage() {
        Ok(found) => unsafe { put_runs(found, cap, runs, n) },
        Err(_) => IRIS_ENGINE_FAULT,
    }
}

/// As `sgi_gr2_scanout_rows`, on `c`; FAULT if the compose panics, which faults the engine.
///
/// # Safety
/// `c` is a live composer, used by one thread at a time; `buf`, `w` and `hgt` as for `sgi_gr2_scanout_rows`.
#[no_mangle]
pub unsafe extern "C" fn sgi_gr2_composer_scanout_rows(c: *mut IrisGr2Composer, first: u32, end: u32, buf: *mut u32, cap: usize, w: *mut u32, hgt: *mut u32) -> c_int {
    if c.is_null() || w.is_null() || hgt.is_null() || (buf.is_null() && cap != 0) {
        return IRIS_ENGINE_ERROR;
    }
    let out = if cap == 0 { &mut [][..] } else { unsafe { std::slice::from_raw_parts_mut(buf, cap) } };
    unsafe { put_size((&mut *c).0.scanout_rows(first, end, out), cap, w, hgt) }
}

/// # Safety
/// `c` is NULL or a composer no other call is using.
#[no_mangle]
pub unsafe extern "C" fn sgi_gr2_composer_free(c: *mut IrisGr2Composer) {
    if !c.is_null() {
        drop(unsafe { Box::from_raw(c) });
    }
}
