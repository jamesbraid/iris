//! The adapter, device and queue the boards share, with the limits the
//! raster kernels need and the errors wgpu reports asynchronously.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(feature = "present")]
use std::sync::OnceLock;
use std::time::Duration;

use parking_lot::{Mutex, ReentrantMutex, RwLock};

/// The window system's display connection, when iris opens a window.
///
/// wgpu's GL backend binds an instance to an EGL display when it is created:
/// with none it takes Mesa's surfaceless platform, which computes but cannot
/// present, so a board's device could never draw the window. Vulkan, Metal
/// and DX12 ignore it. Headless and windowless CI runs never set it, and
/// their instances open without one, as before.
#[cfg(feature = "present")]
static DISPLAY: OnceLock<winit::event_loop::OwnedDisplayHandle> = OnceLock::new();

#[cfg(feature = "present")]
type Display = winit::event_loop::OwnedDisplayHandle;
#[cfg(not(feature = "present"))]
type Display = ();

/// Bind every instance opened from now on to `display`: the event loop's,
/// so the window's surface is on the same connection. Set it before the
/// machine is built, so a board's device can present. The first call wins.
#[cfg(feature = "present")]
pub fn set_display(display: winit::event_loop::OwnedDisplayHandle) {
    let _ = DISPLAY.set(display);
}

/// One device opens at a time: Vulkan loaders before SDK 1.4.350 walk every instance's driver list in
/// vkGetDeviceProcAddr while another thread's vkEnumeratePhysicalDevices frees drivers from its own.
static OPENING: ReentrantMutex<()> = ReentrantMutex::new(());

/// How to open the GPU. All fields have defaults; `backend` is the only
/// one users set.
#[derive(Clone, Debug)]
pub struct GpuOptions {
    /// `auto`, `vulkan`, `metal`, `dx12` or `gl`.
    pub backend: String,
    /// Prefer the discrete adapter.
    pub high_performance: bool,
    /// Ask for the optional features the kernels can use when present
    /// (subgroups, 64-bit integers and atomics, timestamps).
    pub optional_features: bool,
    /// Open a software adapter (lavapipe, SwiftShader, WARP) and only that; without it one is
    /// refused. `SGI_GPU=software` sets it for every caller.
    pub software: bool,
    /// Open a Vulkan device that can import host memory (`Caps::host_import`)
    /// when the adapter allows it.
    pub host_import: bool,
}

impl Default for GpuOptions {
    fn default() -> Self {
        GpuOptions {
            backend: "auto".into(),
            high_performance: true,
            optional_features: true,
            software: false,
            host_import: true,
        }
    }
}

/// What a device opened for host-memory import can do: guest RAM is imported
/// as `slice_bytes` buffers and bound as one array of at most `max_slices`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostImport {
    /// `minImportedHostPointerAlignment`: an imported pointer and length are multiples of it.
    pub alignment: u64,
    /// The largest power of two one storage binding and one buffer can hold.
    pub slice_bytes: u64,
    /// The binding-array length the device was opened with.
    pub max_slices: u32,
}

/// All three are needed for a storage-buffer array indexed by a shader value.
const IMPORT_FEATURES: wgpu::Features = wgpu::Features::BUFFER_BINDING_ARRAY
    .union(wgpu::Features::STORAGE_RESOURCE_BINDING_ARRAY)
    .union(wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING);

/// The array length asked for at open, before the RAM size is known: 4096 slices cover any RAM.
const IMPORT_MAX_SLICES: u32 = 4096;

/// What the device turned out to have, for logs and for kernels that
/// branch on it.
#[derive(Clone, Debug)]
pub struct Caps {
    pub backend: wgpu::Backend,
    pub adapter: String,
    pub device_type: wgpu::DeviceType,
    pub driver: String,
    pub max_storage_binding: u64,
    pub max_buffer: u64,
    pub max_workgroups: u32,
    pub subgroups: bool,
    pub int64: bool,
    pub int64_atomic_min_max: bool,
    pub timestamps: bool,
    /// Set when the device was opened to import host memory.
    pub host_import: Option<HostImport>,
    /// The first of wgpu's default limits a raster unit may lean on that the
    /// adapter falls short of, as "name have < want", or a capability the
    /// units need that it lacks (indirect dispatch); `None` on an adapter
    /// that has it all. The device opens either way (a window only draws a
    /// quad), but a board's GPU raster is written against the defaults and
    /// refuses one that does not (`gate::open_raster_gpu`). Limits that
    /// bound only what a render pipeline passes between its stages are left
    /// out: the raster units are compute kernels, and the scan-out and the
    /// window pass a texture coordinate.
    pub below_default: Option<String>,
}

impl fmt::Display for Caps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} {} ({:?}, {}) storage {} MiB buffer {} MiB groups {} subgroups {} int64 {} int64-atomics {} timestamps {} host-import {}",
            self.backend,
            self.adapter,
            self.device_type,
            self.driver,
            self.max_storage_binding >> 20,
            self.max_buffer >> 20,
            self.max_workgroups,
            self.subgroups,
            self.int64,
            self.int64_atomic_min_max,
            self.timestamps,
            match &self.host_import {
                Some(h) => format!("{} MiB x {}", h.slice_bytes >> 20, h.max_slices),
                None => "none".into(),
            },
        )
    }
}

/// One GPU for the process. Boards hold an `Arc<Gpu>`; they share the
/// queue, so work submitted by two boards is ordered by submission.
pub struct Gpu {
    /// Takes the open lock before the handles below drop (fields drop in order) and `_teardown_end`
    /// gives it back after, so a device is not destroyed while another opens.
    _teardown_begin: TeardownBegin,
    /// The instance and adapter the device came from: a window's surface
    /// for presenting has to come from the same instance, and the adapter
    /// says whether it can present to it (`wgpu/present.rs`).
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub caps: Caps,
    /// The first asynchronous error (validation outside an error scope, or
    /// device loss), shared by every `Gpu` on the device. Checked by
    /// `check()`; a kernel bug shows up here.
    failure: Arc<Failure>,
    /// The readback buffers `read` lends, shared by every `Gpu` on the device.
    readback: Arc<Readback>,
    /// Writes waiting for the next submission (`write`).
    uploads: Mutex<Uploads>,
    /// Held shared across each queue submission by every `Gpu` on the device,
    /// and exclusively by whatever must see the queue still (`quiet_submits`).
    submit_gate: Arc<RwLock<()>>,
    #[cfg(test)]
    host_visible_calls: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    barriers_recorded: std::sync::atomic::AtomicU64,
    _teardown_end: TeardownEnd,
}

/// The NVIDIA driver races vkDestroyDevice against a device open, so a `Gpu` holds `OPENING` while its
/// handles drop; a wgpu handle that outlives its `Gpu` still destroys the device outside the lock.
#[derive(Default)]
struct TeardownBegin;
#[derive(Default)]
struct TeardownEnd;

impl Drop for TeardownBegin {
    fn drop(&mut self) {
        std::mem::forget(OPENING.lock());
    }
}

impl Drop for TeardownEnd {
    fn drop(&mut self) {
        // SAFETY: `TeardownBegin` took the lock on this thread, which drops the whole `Gpu`, and forgot its guard.
        unsafe { OPENING.force_unlock() };
    }
}

/// The first error on a device, which stays, and the machine's reaction to
/// it, run once.
struct Failure {
    /// Set after `error`, so the write path asks with one load.
    failed: AtomicBool,
    error: Mutex<Option<String>>,
    /// Which adapter this is, for the machine's reaction: the error itself stays the device's own text.
    adapter: String,
    fatal: Arc<dyn Fn(&str) + Send + Sync>,
}

impl Failure {
    fn set(&self, msg: String) {
        let first = {
            let mut e = self.error.lock();
            let first = e.is_none();
            if first {
                *e = Some(msg.clone());
                self.failed.store(true, Ordering::Release);
            }
            first
        };
        // Outside the lock: the machine's reaction may look at the device.
        if first {
            (self.fatal)(&format!("{}: {msg}", self.adapter));
        }
    }
}

/// Bytes a readback buffer holds: a whole 1280 x 1024 frame and the region
/// reads the boards make fit at once. Larger reads go through in pieces.
const READBACK_BYTES: u64 = 16 << 20;

/// Test hook: `SGI_GPU_TEST_READ_DELAY_MS` holds every readback that long, as a GPU backlog would.
fn read_delay() -> Option<Duration> {
    static DELAY: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *DELAY.get_or_init(|| std::env::var("SGI_GPU_TEST_READ_DELAY_MS").ok()?.parse().ok().map(Duration::from_millis))
}

/// The readback buffers of a device, lent to one `Gpu::read` at a time and
/// kept for the next, so a board that never reads holds none and boards that
/// read in turn share one.
#[derive(Default)]
struct Readback {
    free: Mutex<Vec<wgpu::Buffer>>,
}

/// Writes queued by `Gpu::write` and `Gpu::write_texture`: copies out of a
/// ring of staging buffers, recorded into one encoder that the next
/// `Gpu::submit` sends ahead of its own work. The ring is made on the first
/// write, and a writer that finds every slot in flight adds one for good.
struct Uploads {
    slots: Vec<UploadSlot>,
    /// The slot being written.
    cur: usize,
    encoder: Option<wgpu::CommandEncoder>,
    /// Work for the end of the next submission (`Gpu::trail`).
    trailer: Option<wgpu::CommandBuffer>,
}

struct UploadSlot {
    buffer: wgpu::Buffer,
    /// In host memory (`host::raw`): the mapping, which stays, and the
    /// memory. Null and None for a wgpu-mapped slot (other backends), which
    /// is unmapped while in flight and mapped again behind it.
    ptr: *mut u8,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    raw: Option<super::host::vk::RawMemory>,
    /// Mapped and writable from `cursor` on.
    mapped: bool,
    cursor: u64,
    /// Written since the last submission.
    used: bool,
    /// Unmapped by the submission being sent: to map again behind it.
    sent: bool,
    /// Set once the slot's last submission is done (the map callback, or
    /// the queue's work-done callback in host memory).
    ready: Arc<std::sync::atomic::AtomicBool>,
}

/// The ring: its first slots and their size. A batch's worst case is
/// about 6 MiB (4096 records of 352 bytes, the boxes, 1024 state slots and
/// the 4 MiB blit stage), so one slot holds a batch; four let four
/// submissions be in flight before the ring grows. A larger write (a
/// mirror upload) is split over slots.
const UPLOAD_SLOTS: usize = 4;
const UPLOAD_SLOT_BYTES: u64 = 8 << 20;

// SAFETY: the mapping is plain memory, reached only under the uploads lock.
unsafe impl Send for UploadSlot {}

impl UploadSlot {
    fn new(device: &wgpu::Device, i: usize) -> UploadSlot {
        let label = format!("upload ring {i}");
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Some((buffer, ptr, raw)) = super::host::raw(device, &label, UPLOAD_SLOT_BYTES, wgpu::BufferUsages::COPY_SRC) {
            #[cfg(not(any(target_os = "linux", target_os = "windows")))]
            let _ = raw;
            return UploadSlot {
                buffer,
                ptr,
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                raw: Some(raw),
                mapped: true,
                cursor: 0,
                used: false,
                sent: false,
                ready,
            };
        }
        UploadSlot {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(&label),
                size: UPLOAD_SLOT_BYTES,
                usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            }),
            ptr: std::ptr::null_mut(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            raw: None,
            mapped: true,
            cursor: 0,
            used: false,
            sent: false,
            ready,
        }
    }

    /// Store `bytes` at `at` of the mapped slot.
    fn store(&self, at: u64, bytes: &[u8]) {
        if self.ptr.is_null() {
            self.buffer.slice(at..at + bytes.len() as u64).get_mapped_range_mut().expect("a mapped upload slot").copy_from_slice(bytes);
        } else {
            // SAFETY: reserve() handed out [at, at + len) inside the slot,
            // which no submission in flight reads.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.ptr.add(at as usize), bytes.len()) };
        }
    }
}

impl Uploads {
    fn new() -> Uploads {
        Uploads { slots: Vec::new(), cur: 0, encoder: None, trailer: None }
    }

    /// Room for `len` bytes (at most a slot): the slot and offset to write
    /// at. Moves to the next slot when the current one is full, and waits
    /// for it when it is still in flight.
    /// `bulk`: this write has already submitted part of itself, so slots
    /// in flight are its own and coming back; wait for one rather than
    /// grow the ring for a one-off large upload.
    /// None once the device has failed: its slots never come back.
    fn reserve(&mut self, gpu: &Gpu, len: u64, bulk: &mut bool) -> Option<(usize, u64)> {
        assert!(len <= UPLOAD_SLOT_BYTES, "an upload piece larger than a slot");
        if self.slots.is_empty() {
            self.slots.extend((0..UPLOAD_SLOTS).map(|i| UploadSlot::new(&gpu.device, i)));
        }
        loop {
            if gpu.check().is_err() {
                return None;
            }
            for s in &mut self.slots {
                if !s.mapped && s.ready.swap(false, std::sync::atomic::Ordering::Acquire) {
                    s.mapped = true;
                    s.cursor = 0;
                }
            }
            let s = &mut self.slots[self.cur];
            if s.mapped && s.cursor + len <= UPLOAD_SLOT_BYTES {
                let at = s.cursor;
                // Copies need 4-byte offsets, mapped ranges 8-byte ones.
                s.cursor = (at + len + 7) & !7;
                s.used = true;
                return Some((self.cur, at));
            }
            // The current slot is full or in flight: a mapped slot nothing
            // was written to yet; else send the writes queued so far, which
            // frees their slots once done; else, every slot being in flight,
            // wait for one within a large write, or add one for good.
            let n = self.slots.len();
            if let Some(k) = (1..n).map(|d| (self.cur + d) % n).find(|&k| self.slots[k].mapped && !self.slots[k].used) {
                self.cur = k;
            } else if self.slots.iter().any(|s| s.used) {
                gpu.submit_locked(self, None, false);
                *bulk = true;
            } else if *bulk {
                if let Err(e) = wait_for(&gpu.device, None) {
                    gpu.fail(&format!("wait for an upload slot: {e}"));
                    return None;
                }
            } else {
                self.slots.push(UploadSlot::new(&gpu.device, n));
                self.cur = n;
                log::info!("wgpu: upload ring grown to {} slots of {} MiB", n + 1, UPLOAD_SLOT_BYTES >> 20);
            }
        }
    }

    fn encoder(&mut self, device: &wgpu::Device) -> &mut wgpu::CommandEncoder {
        self.encoder.get_or_insert_with(|| device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("uploads") }))
    }
}

/// Wait for `submission` (all work with None) for up to ten minutes, warning every 30 s. A cold
/// shader compile on a software rasteriser takes about 25 s, so a short deadline fails a slow device.
fn wait_for(device: &wgpu::Device, submission: Option<wgpu::SubmissionIndex>) -> Result<(), wgpu::PollError> {
    for slice in 1..=20 {
        match device.poll(wgpu::PollType::Wait { submission_index: submission.clone(), timeout: Some(Duration::from_secs(30)) }) {
            Err(wgpu::PollError::Timeout) => log::warn!("wgpu: still waiting for the GPU after {} s", 30 * slice),
            done => return done.map(|_| ()),
        }
    }
    Err(wgpu::PollError::Timeout)
}

/// Poll, then sleep a little, until `done` or `timeout`; true when done. Polls at least once.
fn poll_until(timeout: Duration, mut poll: impl FnMut(), done: impl Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + timeout;
    loop {
        poll();
        if done() {
            return true;
        }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(left.min(Duration::from_micros(50)));
    }
}

impl Drop for Gpu {
    /// The upload ring's host memory is ours to free, once the GPU is done
    /// with it.
    fn drop(&mut self) {
        if self.uploads.get_mut().slots.is_empty() {
            return;
        }
        let _ = wait_for(&self.device, None);
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        for s in &mut self.uploads.get_mut().slots {
            if let Some(raw) = s.raw.take() {
                s.buffer.destroy();
                raw.free();
            }
        }
    }
}

/// `IRIS_WGPU_WARP_DLL`: the full path of a redistributable WARP (`d3d10warp.dll`
/// from the Microsoft.Direct3D.WARP NuGet package), loaded before the first
/// instance so D3D12's software adapter is that build, not Windows' own. It
/// loads only from outside the executable's directory and only if it is newer
/// than the system copy, unless Developer Mode is on; it does not fall back
/// to the system copy, so a failure here is printed and D3D12 then uses
/// Windows' WARP.
#[cfg(windows)]
fn load_warp_override() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
        let Some(path) = iris_env::WGPU_WARP_DLL.get().map(std::ffi::OsStr::new) else { return };
        let wide: Vec<u16> = path.encode_wide().chain([0]).collect();
        // SAFETY: a NUL-terminated wide path; the module stays loaded for the
        // process, as D3D12 expects of the WARP it finds already loaded.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            eprintln!("iris: IRIS_WGPU_WARP_DLL={} did not load: {}", path.display(), std::io::Error::last_os_error());
        } else {
            eprintln!("iris: WARP from IRIS_WGPU_WARP_DLL={}", path.display());
        }
    });
}

impl Gpu {
    /// Open the GPU `opts` asks for. Fails with the reasons each candidate
    /// backend gave when none works. `fatal` runs once, on the first error
    /// the device reports (or `fail` is given), from whichever thread saw it.
    /// `open_any` for a caller with no machine to stop on a loss (a window's own device, a replay, a tool): the
    /// loss is logged, and every later `check()` reports it.
    pub fn standalone(opts: &GpuOptions) -> Result<Arc<Gpu>, String> {
        Self::open_any(opts, Box::new(|why| log::error!("wgpu: {why}")))
    }

    /// The device a board's GPU units run on: `open_any`, refusing an adapter below what they need.
    pub fn new(opts: &GpuOptions, fatal: Box<dyn Fn(&str) + Send + Sync>) -> Result<Arc<Gpu>, String> {
        let gpu = Self::open_any(opts, fatal)?;
        crate::wgpu::gate::check_limits("the GPU raster", &gpu)?;
        Ok(gpu)
    }

    /// As `new`, on any adapter that opens: enough to present, not to rasterise.
    pub fn open_any(opts: &GpuOptions, fatal: Box<dyn Fn(&str) + Send + Sync>) -> Result<Arc<Gpu>, String> {
        // A test run that leaves the GPU to another job (CI's plain test
        // jobs): every device open fails, so each GPU test skips.
        if iris_env::TEST_GPU.get().is_some_and(|m| m.eq_ignore_ascii_case("skip")) {
            return Err("IRIS_TEST_GPU=skip".into());
        }
        #[cfg(windows)]
        load_warp_override();
        let _opening = OPENING.lock();
        let opts = &GpuOptions { software: software_opt_in(opts.software, std::env::var_os("SGI_GPU"))?, ..opts.clone() };
        let fatal: Arc<dyn Fn(&str) + Send + Sync> = Arc::from(fatal);
        // wgpu's own `WGPU_BACKEND` (a comma list: vulkan, metal, dx12, gl)
        // overrides `[graphics] gpu_backend`.
        let candidates = match wgpu::Backends::from_env() {
            Some(backends) => {
                eprintln!("iris: wgpu backend from WGPU_BACKEND ({backends:?}), not backend={}", opts.backend);
                vec![("WGPU_BACKEND", backends)]
            }
            None => candidates(&opts.backend)?,
        };
        let mut failures = Vec::new();
        for (name, backends) in candidates {
            // With the window's display first; without, should the backend
            // refuse it (an EGL with no X11 or Wayland platform), the device
            // still computes and its frames are read back for the window.
            #[cfg(feature = "present")]
            let displays = DISPLAY.get().map(Some).into_iter().chain([None]);
            #[cfg(not(feature = "present"))]
            let displays = [None];
            for display in displays {
                match Self::open(backends, opts, display, Arc::clone(&fatal)) {
                    Ok(gpu) => {
                        log::info!("wgpu: {}", gpu.caps);
                        #[cfg(windows)]
                        if iris_env::WGPU_WARP_DLL.get().is_some() {
                            eprintln!("iris: wgpu: {}", gpu.caps);
                        }
                        return Ok(gpu);
                    }
                    Err(e) => {
                        let how = if display.is_some() { " (with the window's display)" } else { "" };
                        note_failure(&mut failures, name, how, &e);
                    }
                }
            }
        }
        Err(format!("no usable GPU for backend={}: {}", opts.backend, failures.join("; ")))
    }

    #[cfg_attr(not(feature = "present"), allow(unused_variables))]
    fn open(backends: wgpu::Backends, opts: &GpuOptions, display: Option<&Display>, fatal: Arc<dyn Fn(&str) + Send + Sync>) -> Result<Arc<Gpu>, String> {
        let instance = shared_instance(backends, display);
        // wgpu's `WGPU_ADAPTER_NAME`: the first of this backend's adapters
        // whose name contains it (case ignored), for a host with more than
        // one GPU. wgpu's own helper panics when none matches; this fails
        // the open with the names there are.
        if let Some(want) = iris_env::WGPU_ADAPTER.get() {
            let want = want.to_lowercase();
            let adapters = pollster::block_on(instance.enumerate_adapters(backends));
            let names: Vec<String> = adapters.iter().map(|a| a.get_info().name).collect();
            let adapter = adapters
                .into_iter()
                .find(|a| a.get_info().name.to_lowercase().contains(&want))
                .ok_or_else(|| format!("IRIS_WGPU_ADAPTER={want} matches none of {names:?}"))?;
            return Self::open_adapter(instance, adapter, opts, fatal);
        }
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: if opts.high_performance {
                wgpu::PowerPreference::HighPerformance
            } else {
                wgpu::PowerPreference::None
            },
            force_fallback_adapter: opts.software,
            compatible_surface: None,
            ..Default::default()
        }))
        .map_err(|e| format!("request adapter: {e}"))?;
        Self::open_adapter(instance, adapter, opts, fatal)
    }

    fn open_adapter(instance: wgpu::Instance, adapter: wgpu::Adapter, opts: &GpuOptions, fatal: Arc<dyn Fn(&str) + Send + Sync>) -> Result<Arc<Gpu>, String> {
        let info = adapter.get_info();
        refuse_software(&info, opts.software)?;
        let have = adapter.features();
        let limits = adapter.limits();

        // Features: only what is there. Kernels branch on `caps`.
        let mut features = wgpu::Features::empty();
        if opts.optional_features {
            for f in [
                wgpu::Features::SUBGROUP,
                wgpu::Features::SHADER_INT64,
                wgpu::Features::SHADER_INT64_ATOMIC_MIN_MAX,
                wgpu::Features::TIMESTAMP_QUERY,
                wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
            ] {
                if have.contains(f) {
                    features |= f;
                }
            }
        }
        // Limits: the adapter's own for buffer sizes, so a 128 MiB board
        // memory is one binding; the defaults elsewhere.
        // The defaults, lowered to what the adapter has where it has less
        // (the iOS simulator's GPU has 15 inter-stage variables, not 16):
        // asking for more than it offers fails the device request outright.
        // What fell short is kept for the boards, which do need the defaults.
        let mut below_default = None;
        wgpu::Limits::default().check_limits_with_fail_fn(&limits, false, |name, want, have| {
            // 15, not 16, on the iOS simulator's GPU; see `Caps::below_default`.
            if name != "max_inter_stage_shader_variables" {
                below_default.get_or_insert_with(|| format!("{name} {have} < {want}"));
            }
        });
        // Nor without indirect dispatch, which every unit's batches use: the
        // iOS simulator's GPU has none (devices from the A9 on do).
        if !adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::INDIRECT_EXECUTION) {
            below_default.get_or_insert_with(|| "no indirect dispatch".to_string());
        }
        #[cfg(any(test, feature = "test-support"))]
        if crate::wgpu::test_gpu::SHORT_ADAPTER.get() {
            below_default.get_or_insert_with(|| "test adapter".to_string());
        }
        let mut required = wgpu::Limits::default().or_worse_values_from(&limits);
        required.max_storage_buffer_binding_size = limits.max_storage_buffer_binding_size;
        required.max_buffer_size = limits.max_buffer_size;
        required.max_storage_buffers_per_shader_stage =
            limits.max_storage_buffers_per_shader_stage.min(16).max(required.max_storage_buffers_per_shader_stage);
        required.max_compute_workgroups_per_dimension = limits.max_compute_workgroups_per_dimension;
        required.max_compute_invocations_per_workgroup = limits.max_compute_invocations_per_workgroup;
        required.max_compute_workgroup_storage_size = limits.max_compute_workgroup_storage_size;

        let desc = wgpu::DeviceDescriptor {
            label: Some("IRIS wgpu raster"),
            required_features: features,
            required_limits: required,
            // Small blocks for what is suballocated: the default (256 MiB
            // of device memory, 64 MiB of mappable memory a block) more than
            // doubled what a board took. Large buffers (a board's memory)
            // get blocks of their own either way.
            memory_hints: wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: (4 << 20)..(32 << 20) },
            ..Default::default()
        };
        let ((device, queue), host_import) = match opts.host_import.then(|| open_importing(&adapter, &desc)).flatten() {
            Some((dq, h)) => (dq, Some(h)),
            None => (pollster::block_on(adapter.request_device(&desc)).map_err(|e| format!("request device on {}: {e}", info.name))?, None),
        };

        let failure = Arc::new(Failure { failed: AtomicBool::new(false), error: Mutex::new(None), adapter: info.name.clone(), fatal });
        let sink = Arc::clone(&failure);
        device.on_uncaptured_error(Arc::new(move |e| {
            let msg = format!("wgpu error: {e}");
            log::error!("{msg}");
            sink.set(msg);
        }));
        let sink = Arc::clone(&failure);
        device.set_device_lost_callback(move |reason, msg| {
            let msg = format!("wgpu device lost ({reason:?}): {msg}");
            log::error!("{msg}");
            sink.set(msg);
        });

        let caps = Caps {
            below_default,
            backend: info.backend,
            adapter: info.name.clone(),
            device_type: info.device_type,
            driver: format!("{} {}", info.driver, info.driver_info),
            max_storage_binding: limits.max_storage_buffer_binding_size,
            max_buffer: limits.max_buffer_size,
            max_workgroups: limits.max_compute_workgroups_per_dimension,
            subgroups: features.contains(wgpu::Features::SUBGROUP),
            int64: features.contains(wgpu::Features::SHADER_INT64),
            int64_atomic_min_max: features.contains(wgpu::Features::SHADER_INT64_ATOMIC_MIN_MAX),
            timestamps: features.contains(wgpu::Features::TIMESTAMP_QUERY),
            host_import,
        };
        let uploads = Mutex::new(Uploads::new());
        Ok(Arc::new(Gpu { _teardown_begin: TeardownBegin, _teardown_end: TeardownEnd, instance, adapter, device, queue, caps, failure, readback: Arc::default(), uploads, submit_gate: Arc::default(), #[cfg(test)] host_visible_calls: Default::default(), #[cfg(test)] barriers_recorded: Default::default() }))
    }

    /// The first asynchronous error, if any. Kernels that misbehave are
    /// reported here, not at the call that queued them.
    pub fn check(&self) -> Result<(), String> {
        if !self.failure.failed.load(Ordering::Acquire) {
            return Ok(());
        }
        Err(self.failure.error.lock().clone().unwrap_or_default())
    }

    /// Run `f` with no submission to the queue in flight and none starting, from any `Gpu` on
    /// the device: the queue's own lock is only held across one submit, and a configure that finds
    /// another thread's submission fails.
    pub fn quiet_submits<R>(&self, f: impl FnOnce() -> R) -> R {
        let _quiet = self.submit_gate.write();
        f()
    }

    /// Configure `surface` for this device. wgpu waits for the queue to drain first and fails the
    /// configure if another thread submitted meanwhile, so no `Gpu` on the device submits across
    /// it (`quiet_submits`). A failure is the surface's, returned here: an uncaptured one would
    /// stay in [`Gpu::check`] and fail every board on the device.
    pub fn configure_surface(&self, surface: &wgpu::Surface<'_>, config: &wgpu::SurfaceConfiguration) -> Result<(), String> {
        self.quiet_submits(|| {
            let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
            surface.configure(&self.device, config);
            match pollster::block_on(scope.pop()) {
                Some(e) => Err(format!("configure surface {}x{}: {e}", config.width, config.height)),
                None => Ok(()),
            }
        })
    }

    /// Record `msg` as the device's error, if it has none yet, and raise the
    /// fatal callback. For a failure the device did not report itself (a
    /// refused readback, a wait that timed out): the caller has no result it
    /// can substitute, so the machine stops rather than carry on with a
    /// stale mirror.
    pub fn fail(&self, msg: &str) {
        log::error!("wgpu: {msg}");
        self.failure.set(msg.to_string());
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn inject_device_loss(&self, message: &str) {
        self.failure.set(format!("wgpu device lost (test): {message}"));
    }

    /// Another handle on the same device and queue, with an upload ring of
    /// its own (made on its first write). The error, and so the fatal
    /// callback, is shared: a loss is every board's.
    pub fn share(self: &Arc<Self>) -> Arc<Gpu> {
        Arc::new(Gpu {
            _teardown_begin: TeardownBegin,
            instance: self.instance.clone(),
            adapter: self.adapter.clone(),
            device: self.device.clone(),
            queue: self.queue.clone(),
            caps: self.caps.clone(),
            failure: Arc::clone(&self.failure),
            readback: Arc::clone(&self.readback),
            uploads: Mutex::new(Uploads::new()),
            submit_gate: Arc::clone(&self.submit_gate),
            #[cfg(test)]
            host_visible_calls: Default::default(),
            #[cfg(test)]
            barriers_recorded: Default::default(),
            _teardown_end: TeardownEnd,
        })
    }

    /// Submit one command buffer, after the writes queued so far.
    pub fn submit(&self, encoder: wgpu::CommandEncoder) -> wgpu::SubmissionIndex {
        self.submit_with(encoder, false)
    }

    /// As `submit`, and the GPU's writes are visible to the host once the submission completes.
    /// The barrier is a second command buffer: wgpu forbids raw commands in an encoder it recorded.
    /// Without `Caps::host_import` it is `submit`.
    pub fn submit_host_visible(&self, encoder: wgpu::CommandEncoder) -> wgpu::SubmissionIndex {
        #[cfg(test)]
        self.host_visible_calls.fetch_add(1, Ordering::Relaxed);
        self.submit_with(encoder, true)
    }

    #[cfg(test)]
    pub(crate) fn host_visible_submits(&self) -> u64 {
        self.host_visible_calls.load(Ordering::Relaxed)
    }

    /// Barriers actually recorded and finished, as opposed to asked for.
    #[cfg(test)]
    pub(crate) fn host_barriers_recorded(&self) -> u64 {
        self.barriers_recorded.load(Ordering::Relaxed)
    }

    /// Send `work` at the end of the next submission, instead of a second submit and wait. One
    /// trailer is held: a second call before that submission replaces the first, unsent.
    pub fn trail(&self, work: wgpu::CommandBuffer) {
        self.uploads.lock().trailer = Some(work);
    }

    fn submit_with(&self, encoder: wgpu::CommandEncoder, host_visible: bool) -> wgpu::SubmissionIndex {
        let mut u = self.uploads.lock();
        let index = self.submit_locked(&mut u, Some(encoder), host_visible);
        drop(u);
        // The ring's slots come back as their maps complete, which a poll
        // reports.
        let _ = self.device.poll(wgpu::PollType::Poll);
        index
    }

    /// Submit the queued writes and then `encoder`; unmap the slots the
    /// writes used and map them again behind the submission.
    fn submit_locked(&self, u: &mut Uploads, encoder: Option<wgpu::CommandEncoder>, host_visible: bool) -> wgpu::SubmissionIndex {
        let up = u.encoder.take().map(|e| e.finish());
        for s in &mut u.slots {
            if s.used {
                if s.ptr.is_null() {
                    s.buffer.unmap();
                }
                s.mapped = false;
                s.used = false;
                s.sent = true;
            }
        }
        // An upload-only submission leaves it for the one that has the work.
        let tail = if encoder.is_some() { u.trailer.take() } else { None };
        let barrier = if host_visible { self.host_read_barrier() } else { None };
        let index = {
            let _going = self.submit_gate.read();
            self.queue.submit(up.into_iter().chain(encoder.map(|e| e.finish())).chain(tail).chain(barrier))
        };
        for s in &mut u.slots {
            if std::mem::take(&mut s.sent) {
                let ready = Arc::clone(&s.ready);
                if !s.ptr.is_null() {
                    self.queue.on_submitted_work_done(move || ready.store(true, std::sync::atomic::Ordering::Release));
                    continue;
                }
                s.buffer.slice(..).map_async(wgpu::MapMode::Write, move |r| {
                    if r.is_ok() {
                        ready.store(true, std::sync::atomic::Ordering::Release);
                    }
                });
            }
        }
        index
    }

    /// One global barrier from compute and transfer writes to host reads, in an encoder of its own.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn host_read_barrier(&self) -> Option<wgpu::CommandBuffer> {
        type Vulkan = wgpu::hal::api::Vulkan;
        self.caps.host_import?;
        let mut enc = self.encoder("host-read barrier");
        // SAFETY: the encoder is fresh and only touched through the raw API; its handle is not destroyed.
        let recorded = unsafe {
            self.device.as_hal::<Vulkan>().is_some_and(|device| {
                enc.as_hal_mut::<Vulkan, _, _>(|e| {
                    e.is_some_and(|e| {
                        cmd_host_read_barrier(device.raw_device(), e.raw_handle());
                        true
                    })
                })
            })
        };
        self.finish_barrier(enc, recorded)
    }

    /// The barrier's command buffer, or a device fault when it could not be recorded.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn finish_barrier(&self, enc: wgpu::CommandEncoder, recorded: bool) -> Option<wgpu::CommandBuffer> {
        if !recorded {
            // Reads of imported memory would see stale bytes: a device fault, not something to skip.
            self.fail("host-read barrier: no Vulkan command encoder");
            return None;
        }
        #[cfg(test)]
        self.barriers_recorded.fetch_add(1, Ordering::Relaxed);
        Some(enc.finish())
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    fn host_read_barrier(&self) -> Option<wgpu::CommandBuffer> {
        None
    }

    /// Queue a write of `bytes` at `offset` of `target`, as
    /// `Queue::write_buffer` does: it lands before the work of the next
    /// `submit`. Offset and length must be multiples of 4.
    /// After a device failure it does nothing: a lost device's mapped slots
    /// stop mapping, and every call that returns a result reports the failure.
    pub fn write(&self, target: &wgpu::Buffer, offset: u64, bytes: &[u8]) {
        let mut u = self.uploads.lock();
        let mut bulk = false;
        for (i, piece) in bytes.chunks(UPLOAD_SLOT_BYTES as usize).enumerate() {
            let Some((slot, at)) = u.reserve(self, piece.len() as u64, &mut bulk) else { return };
            let buffer = u.slots[slot].buffer.clone();
            u.slots[slot].store(at, piece);
            u.encoder(&self.device).copy_buffer_to_buffer(&buffer, at, target, offset + i as u64 * UPLOAD_SLOT_BYTES, piece.len() as u64);
        }
    }

    /// Queue a write of `height` rows of `width` texels (4 bytes each,
    /// `stride` texels apart in `rows`) to the top-left of `texture`, as
    /// `Queue::write_texture` does.
    pub fn write_texture(&self, texture: &wgpu::Texture, rows: &[u32], stride: usize, width: u32, height: u32) {
        let pitch = (4 * width as u64).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64);
        let per_piece = (UPLOAD_SLOT_BYTES / pitch).max(1) as u32;
        let mut u = self.uploads.lock();
        let mut bulk = false;
        let mut y0 = 0;
        while y0 < height {
            let n = per_piece.min(height - y0);
            let Some((slot, at)) = u.reserve(self, n as u64 * pitch, &mut bulk) else { return };
            let buffer = u.slots[slot].buffer.clone();
            for r in 0..n as usize {
                let src = &rows[(y0 as usize + r) * stride..][..width as usize];
                u.slots[slot].store(at + r as u64 * pitch, bytemuck::cast_slice(src));
            }
            u.encoder(&self.device).copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: at, bytes_per_row: Some(pitch as u32), rows_per_image: Some(n) } },
                wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d { x: 0, y: y0, z: 0 }, aspect: wgpu::TextureAspect::All },
                wgpu::Extent3d { width, height: n, depth_or_array_layers: 1 },
            );
            y0 += n;
        }
    }

    /// Block until `submission` has finished (or everything, with None).
    pub fn wait(&self, submission: Option<wgpu::SubmissionIndex>) -> Result<(), String> {
                crate::pf_scope!(crate::perfetto::events::WGPU_WAIT);
        let waited = wait_for(&self.device, submission);
        // wgpu cannot wait for a submission it refused (a pipeline that
        // failed to build, a lost device); the error that refused it is
        // the one to report.
        self.check()?;
        if let Err(e) = waited {
            // A wait that fails leaves the work in an unknown state.
            self.fail(&format!("wait for GPU: {e}"));
        }
        self.check()
    }

    /// Read `ranges` (offset, length; each 4-aligned, inside `src`) of `src`
    /// into `out`, concatenated in order; `out` must be exactly their total
    /// length. Waits for every submission so far, so the bytes include all
    /// work queued before the call, and changes `out` only for the pieces
    /// that arrived. `src` needs `COPY_SRC`.
    /// A read that fails drops its staging buffer instead of returning it.
    pub fn read(&self, src: &wgpu::Buffer, ranges: &[(u64, u64)], out: &mut [u8]) -> Result<(), String> {
        let span: u64 = ranges.iter().map(|r| r.1).sum();
        if span != out.len() as u64 {
            return Err(format!("readback: {} bytes asked for, room for {}", span, out.len()));
        }
        if span == 0 {
            return Ok(());
        }
        if let Some(d) = read_delay() {
            std::thread::sleep(d);
        }
        self.check()?;
        let staging = self.readback.free.lock().pop().unwrap_or_else(|| {
            self.buffer("readback", READBACK_BYTES, wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST)
        });
        self.read_through(&staging, src, ranges, out)?;
        self.readback.free.lock().push(staging);
        self.check()
    }

    /// As `read`, into a new vector.
    pub fn read_vec(&self, src: &wgpu::Buffer, ranges: &[(u64, u64)]) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; ranges.iter().map(|r| r.1).sum::<u64>() as usize];
        self.read(src, ranges, &mut out)?;
        Ok(out)
    }

    fn read_through(&self, staging: &wgpu::Buffer, src: &wgpu::Buffer, ranges: &[(u64, u64)], out: &mut [u8]) -> Result<(), String> {
        let mut ranges = ranges.iter().copied().peekable();
        let mut rest: Option<(u64, u64)> = None;
        let mut done = 0usize;
        loop {
            // Fill the buffer with as much of the ranges as fits.
            let mut enc = self.encoder("readback");
            let mut at = 0;
            while at < READBACK_BYTES {
                let Some((off, len)) = rest.take().or_else(|| ranges.next()) else { break };
                debug_assert!(off % 4 == 0 && len % 4 == 0 && off + len <= src.size());
                let n = len.min(READBACK_BYTES - at);
                enc.copy_buffer_to_buffer(src, off, staging, at, n);
                at += n;
                if n < len {
                    rest = Some((off + n, len - n));
                }
            }
            if at == 0 {
                return Ok(());
            }
            let submission = self.submit(enc);
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            staging.slice(..at).map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send(r);
            });
            let piece = (|| {
                self.wait(Some(submission))?;
                rx.recv().map_err(|e| format!("readback callback: {e}"))?.map_err(|e| format!("map readback: {e}"))?;
                let view = staging.slice(..at).get_mapped_range().map_err(|e| format!("readback range: {e}"))?;
                out[done..done + at as usize].copy_from_slice(&view);
                Ok::<(), String>(())
            })();
            // A wait that timed out leaves the map pending: wgpu refuses any
            // submission that uses a buffer not idle. Unmap aborts it, and
            // the caller drops the buffer.
            staging.unmap();
            piece?;
            done += at as usize;
            if rest.is_none() && ranges.peek().is_none() {
                return Ok(());
            }
        }
    }

    /// Let callbacks run without blocking.
    pub fn poll(&self) {
        let _ = self.device.poll(wgpu::PollType::Poll);
    }

    /// Poll until everything submitted so far (not only `submission`) finishes or `timeout` passes; true if it did.
    /// Not wgpu's timed wait, which panics when another thread's poll empties the queue after its fence read.
    pub fn wait_timeout(&self, _submission: Option<wgpu::SubmissionIndex>, timeout: Duration) -> Result<bool, String> {
        let finished = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&finished);
        self.queue.on_submitted_work_done(move || flag.store(true, Ordering::Release));
        let done = poll_until(timeout, || self.poll(), || finished.load(Ordering::Acquire));
        self.check()?;
        Ok(done)
    }

    /// Run `f` after every submission so far has finished. The callback
    /// runs on a wgpu thread or inside a later `poll`; keep it short.
    pub fn on_done(&self, f: impl FnOnce() + Send + 'static) {
        self.queue.on_submitted_work_done(f);
    }

    /// A command encoder with a label.
    pub fn encoder(&self, label: &str) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) })
    }

    /// A buffer of `size` bytes with `usage`, zeroed.
    pub fn buffer(&self, label: &str, size: u64, usage: wgpu::BufferUsages) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false })
    }
}

/// Record into `cb` the barrier that makes shader and transfer writes visible to host reads.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn cmd_host_read_barrier(device: &ash::Device, cb: ash::vk::CommandBuffer) {
    use ash::vk;
    let barrier = [vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::HOST_READ)];
    // SAFETY: `cb` is a command buffer in the recording state, owned by the caller.
    unsafe {
        device.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::HOST, vk::DependencyFlags::empty(), &barrier, &[], &[]);
    }
}

/// A device opened from `desc` that can import host memory, or None to open the plain one: the
/// adapter cannot, or the open failed (logged).
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn open_importing(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>) -> Option<((wgpu::Device, wgpu::Queue), HostImport)> {
    let plan = import_plan(adapter)?;
    match open_with_extension(adapter, desc, &plan) {
        Ok(dq) => Some((dq, plan)),
        Err(e) => {
            log::warn!("wgpu: no host-memory import on {}: {e}", adapter.get_info().name);
            None
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn open_importing(_adapter: &wgpu::Adapter, _desc: &wgpu::DeviceDescriptor<'_>) -> Option<((wgpu::Device, wgpu::Queue), HostImport)> {
    None
}

/// What the adapter can import, from its features, limits and Vulkan properties.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn import_plan(adapter: &wgpu::Adapter) -> Option<HostImport> {
    use ash::vk;
    let limits = adapter.limits();
    if !adapter.features().contains(IMPORT_FEATURES) || limits.max_binding_array_elements_per_shader_stage == 0 {
        return None;
    }
    // SAFETY: only reads the physical device's properties.
    let hal = unsafe { adapter.as_hal::<wgpu::hal::api::Vulkan>() }?;
    let shared = hal.shared_instance();
    if !hal.physical_device_capabilities().supports_extension(vk::EXT_EXTERNAL_MEMORY_HOST_NAME) || shared.instance_api_version() < vk::API_VERSION_1_1 {
        return None;
    }
    let mut host = vk::PhysicalDeviceExternalMemoryHostPropertiesEXT::default();
    {
        let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut host);
        // SAFETY: the instance is 1.1 or later and `props` chains a struct of the extension checked above.
        unsafe { shared.raw_instance().get_physical_device_properties2(hal.raw_physical_device(), &mut props) };
    }
    let alignment = host.min_imported_host_pointer_alignment;
    let most = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
    if !alignment.is_power_of_two() || most == 0 {
        return None;
    }
    let slice_bytes = 1u64 << most.ilog2();
    (slice_bytes >= alignment).then_some(HostImport { alignment, slice_bytes, max_slices: limits.max_binding_array_elements_per_shader_stage.min(IMPORT_MAX_SLICES) })
}

/// Open the device through wgpu-hal with `VK_EXT_external_memory_host` on, which `request_device` cannot do.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn open_with_extension(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>, plan: &HostImport) -> Result<(wgpu::Device, wgpu::Queue), String> {
    let mut desc = desc.clone();
    desc.required_features |= IMPORT_FEATURES;
    desc.required_limits.max_binding_array_elements_per_shader_stage = plan.max_slices;
    // SAFETY: the adapter is a Vulkan one (`import_plan`) and the features and limits are ones it reported.
    let open = unsafe {
        let hal = adapter.as_hal::<wgpu::hal::api::Vulkan>().ok_or("not a Vulkan adapter")?;
        hal.open_with_callback(
            desc.required_features,
            &desc.required_limits,
            &desc.memory_hints,
            Some(Box::new(|args| args.extensions.push(ash::vk::EXT_EXTERNAL_MEMORY_HOST_NAME))),
        )
        .map_err(|e| format!("open device: {e:?}"))?
    };
    // SAFETY: `open` came from this adapter with the features in `desc`.
    unsafe { adapter.create_device_from_hal(open, &desc) }.map_err(|e| format!("create device: {e}"))
}

/// Record why `name` failed. The retry without the window's display fails the same way: say it once.
fn note_failure(failures: &mut Vec<String>, name: &str, how: &str, e: &str) {
    let tail = format!(": {e}");
    if !failures.iter().any(|f| f.starts_with(name) && f.ends_with(&tail)) {
        failures.push(format!("{name}{how}{tail}"));
    }
}

/// `SGI_GPU=software` (any case) opts into a software adapter; unset, empty and `off` (QEMU's own
/// switch) leave `option`, and any other value is an error.
fn software_opt_in(option: bool, env: Option<std::ffi::OsString>) -> Result<bool, String> {
    let Some(value) = env else { return Ok(option) };
    match value.to_str().map(str::to_ascii_lowercase).as_deref() {
        Some("" | "off") => Ok(option),
        Some("software") => Ok(true),
        _ => Err(format!("SGI_GPU={}: the only value is `software`; unset it to use a hardware adapter", value.to_string_lossy())),
    }
}

/// Whether `info` is a renderer on the host CPU. GL types softpipe and swrast
/// `Other`, so that type is judged by name; a virtual GPU is never one.
fn is_software(info: &wgpu::AdapterInfo) -> bool {
    let name = info.name.to_lowercase();
    match info.device_type {
        wgpu::DeviceType::Cpu => true,
        wgpu::DeviceType::Other => ["llvmpipe", "lavapipe", "softpipe", "swiftshader", "swrast", "basic render driver"].iter().any(|n| name.contains(n)),
        _ => false,
    }
}

/// Refuse a software adapter unless `software`: the GPU path would run on
/// the host CPU, which `raster = "cpu"` does without the GPU layer.
fn refuse_software(info: &wgpu::AdapterInfo, software: bool) -> Result<(), String> {
    if software || !is_software(info) {
        return Ok(());
    }
    Err(format!(
        "GPU adapter {:?} ({:?}, {:?}) is a software renderer, so the GPU path would run on the host CPU: \
         use the CPU rasteriser (QEMU x-gpu=off, iris raster = \"cpu\"), or set SGI_GPU=software to run on it",
        info.name, info.backend, info.device_type,
    ))
}

fn candidates(backend: &str) -> Result<Vec<(&'static str, wgpu::Backends)>, String> {
    Ok(match backend {
        "vulkan" => vec![("vulkan", wgpu::Backends::VULKAN)],
        "metal" => vec![("metal", wgpu::Backends::METAL)],
        "dx12" => vec![("dx12", wgpu::Backends::DX12)],
        "gl" => vec![("gl", wgpu::Backends::GL)],
        // Every Apple system: iOS has Metal alone.
        "auto" if cfg!(target_vendor = "apple") => vec![("metal", wgpu::Backends::METAL)],
        "auto" if cfg!(target_os = "windows") => {
            vec![("vulkan", wgpu::Backends::VULKAN), ("dx12", wgpu::Backends::DX12)]
        }
        "auto" => vec![("vulkan", wgpu::Backends::VULKAN), ("gl", wgpu::Backends::GL)],
        other => return Err(format!("backend={other}: want auto, vulkan, metal, dx12 or gl")),
    })
}

/// The process's one wgpu Instance per backend set and display: each Instance made and dropped leaks
/// glibc static TLS under the NVIDIA driver. wgpu's environment variables are read when it is first made.
#[cfg_attr(not(feature = "present"), allow(unused_variables))]
fn shared_instance(backends: wgpu::Backends, display: Option<&Display>) -> wgpu::Instance {
    let key = (backends.bits(), display.is_some());
    let mut cache = INSTANCES.lock();
    if let Some((_, instance)) = cache.iter().find(|(k, _)| *k == key) {
        return instance.clone();
    }
    #[cfg(feature = "present")]
    let desc = match display {
        Some(d) => wgpu::InstanceDescriptor::new_with_display_handle(Box::new(d.clone())),
        None => wgpu::InstanceDescriptor::new_without_display_handle(),
    };
    #[cfg(not(feature = "present"))]
    let desc = wgpu::InstanceDescriptor::new_without_display_handle();
    let mut desc = desc.with_env();
    desc.backends = backends;
    let instance = wgpu::Instance::new(desc);
    cache.push((key, instance.clone()));
    instance
}

type InstanceKey = (u32, bool);
static INSTANCES: Mutex<Vec<(InstanceKey, wgpu::Instance)>> = Mutex::new(Vec::new());

#[cfg(test)]
mod failure_tests {
    use super::*;

    /// The machine's reaction names the adapter, and runs once, on the first failure only.
    #[test]
    fn the_fatal_callback_names_the_adapter_and_runs_once() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let sink = told.clone();
        let failure = Failure { failed: AtomicBool::new(false), error: Mutex::new(None), adapter: "RTX 4090".into(), fatal: Arc::new(move |m| sink.lock().push(m.to_string())) };
        failure.set("wgpu device lost (Unknown): gone".into());
        failure.set("wgpu error: later".into());
        assert_eq!(*told.lock(), ["RTX 4090: wgpu device lost (Unknown): gone"]);
        assert_eq!(failure.error.lock().as_deref(), Some("wgpu device lost (Unknown): gone"), "the stored error is the device's text");
    }
}

#[cfg(test)]
pub(crate) mod import_tests {
    use super::*;

    /// None when there is no GPU, unless `IRIS_TEST_GPU` requires one, which fails instead.
    pub(crate) fn gpu(opts: GpuOptions) -> Option<Arc<Gpu>> {
        match Gpu::standalone(&opts) {
            Ok(g) => Some(g),
            Err(e) => {
                if super::super::test_gpu::required() {
                    panic!("no GPU: {e}");
                }
                eprintln!("skipped: {e}");
                None
            }
        }
    }

    #[test]
    fn caps_report_import_consistently() {
        let Some(on) = gpu(GpuOptions::default()) else { return };
        if let Some(h) = on.caps.host_import {
            assert!(h.alignment.is_power_of_two() && h.slice_bytes.is_power_of_two());
            assert!(h.slice_bytes >= h.alignment);
            assert!(h.slice_bytes <= on.caps.max_storage_binding && h.slice_bytes <= on.caps.max_buffer);
            assert!((1..=4096).contains(&h.max_slices));
            assert!(on.caps.to_string().contains("host-import"));
        }
        let Some(off) = gpu(GpuOptions { host_import: false, ..GpuOptions::default() }) else { return };
        assert_eq!(off.caps.host_import, None);
    }

    #[test]
    fn submit_host_visible_submits_in_order_after_writes() {
        let Some(gpu) = gpu(GpuOptions::default()) else { return };
        let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST;
        let (src, dst) = (gpu.buffer("src", 64, usage), gpu.buffer("dst", 64, usage));
        let bytes: Vec<u8> = (0..64).map(|i| i as u8 ^ 0x5a).collect();
        gpu.write(&src, 0, &bytes);
        let mut enc = gpu.encoder("copy");
        enc.copy_buffer_to_buffer(&src, 0, &dst, 0, 64);
        let done = gpu.submit_host_visible(enc);
        gpu.wait(Some(done)).unwrap();
        assert_eq!(gpu.read_vec(&dst, &[(0, 64)]).unwrap(), bytes);
        gpu.check().unwrap();
        assert_eq!(gpu.host_visible_submits(), 1);
    }

    /// A timed wait returns once the submission is done, with its callbacks run, a wait on nothing in flight returns at once, and a failed device is reported.
    #[test]
    fn a_timed_wait_returns_when_the_submission_is_done() {
        let Some(gpu) = gpu(GpuOptions::default()) else { return };
        let usage = wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST;
        let (a, b) = (gpu.buffer("a", 64, usage), gpu.buffer("b", 64, usage));
        let ran = Arc::new(AtomicBool::new(false));
        let mut enc = gpu.encoder("copy");
        enc.copy_buffer_to_buffer(&a, 0, &b, 0, 64);
        let sub = gpu.submit(enc);
        let flag = Arc::clone(&ran);
        gpu.on_done(move || flag.store(true, Ordering::Release));
        assert!(gpu.wait_timeout(Some(sub), Duration::from_secs(30)).unwrap());
        assert!(ran.load(Ordering::Acquire), "the done callback ran in the wait");
        assert!(gpu.wait_timeout(None, Duration::from_secs(30)).unwrap());
        gpu.check().unwrap();
        gpu.fail("gone");
        assert!(gpu.wait_timeout(None, Duration::from_secs(30)).unwrap_err().contains("gone"), "a failed device is reported");
    }

    /// Another thread's poll must not trip wgpu's queue-empty assertion in a timed wait. The window
    /// is tiny, so it runs 30 s; the old wait panicked in 5 to 25 s on an RTX 4090. A software adapter
    /// never hit it, so it is skipped there.
    #[test]
    fn a_timed_wait_survives_a_concurrent_poll() {
        let Some(gpu) = gpu(GpuOptions::default()) else { return };
        if gpu.adapter.get_info().device_type == wgpu::DeviceType::Cpu {
            eprintln!("skipped: a software adapter does not race");
            return;
        }
        let usage = wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST;
        let (a, b) = (gpu.buffer("a", 4096, usage), gpu.buffer("b", 4096, usage));
        let stop = Arc::new(AtomicBool::new(false));
        let poller = {
            let (g, s) = (Arc::clone(&gpu), Arc::clone(&stop));
            std::thread::spawn(move || {
                while !s.load(Ordering::Relaxed) {
                    g.poll();
                }
            })
        };
        let end = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < end {
            let mut enc = gpu.encoder("copy");
            enc.copy_buffer_to_buffer(&a, 0, &b, 0, 4096);
            let sub = gpu.submit(enc);
            gpu.wait_timeout(Some(sub), Duration::from_micros(20)).unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        poller.join().unwrap();
        gpu.wait(None).unwrap();
        gpu.check().unwrap();
    }

    /// Needs no GPU: it polls at least once, sleeps between polls, stops when done and gives up at the timeout.
    #[test]
    fn poll_until_stops_when_done_and_at_the_timeout() {
        let polls = std::cell::Cell::new(0u32);
        assert!(poll_until(Duration::from_secs(30), || polls.set(polls.get() + 1), || polls.get() == 3));
        assert_eq!(polls.get(), 3);
        polls.set(0);
        assert!(!poll_until(Duration::ZERO, || polls.set(polls.get() + 1), || false));
        assert_eq!(polls.get(), 1);
        polls.set(0);
        let start = std::time::Instant::now();
        assert!(!poll_until(Duration::from_millis(200), || polls.set(polls.get() + 1), || false));
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(200) && took < Duration::from_secs(5), "{took:?}");
        assert!(polls.get() < 4001, "sleeps between polls: {} polls", polls.get());
    }

    /// Opening and dropping a device over and over must keep finding the adapter: an Instance made and
    /// dropped each time leaked glibc static TLS until the NVIDIA driver no longer loaded (26 opens).
    #[test]
    fn many_opens_keep_finding_the_adapter() {
        let Some(first) = gpu(GpuOptions::default()) else { return };
        let (name, backend) = (first.adapter.get_info().name, first.adapter.get_info().backend);
        drop(first);
        for i in 0..200 {
            let g = Gpu::standalone(&GpuOptions::default()).unwrap_or_else(|e| panic!("open {i}: {e}"));
            assert_eq!(g.adapter.get_info().name, name, "open {i}");
        }
        if std::env::var_os("WGPU_BACKEND").is_none() {
            let bits = wgpu::Backends::from(backend).bits();
            assert_eq!(INSTANCES.lock().iter().filter(|(k, _)| k.0 == bits).count(), 1, "one Instance served every open");
        }
    }

    /// Records, as wgpu drops it with the device, whether this thread holds the open lock.
    struct HeldAtDrop(Arc<Mutex<Vec<bool>>>);

    impl Drop for HeldAtDrop {
        fn drop(&mut self) {
            self.0.lock().push(OPENING.is_owned_by_current_thread());
        }
    }

    /// The held-at-drop record of `gpu`'s device, written when its last handle goes.
    fn watch(gpu: &Gpu) -> Arc<Mutex<Vec<bool>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let held = HeldAtDrop(Arc::clone(&seen));
        gpu.device.set_device_lost_callback(move |_, _| {
            let _ = &held;
        });
        seen
    }

    /// wgpu destroys the device with the last handle, and the open lock is held for it, on the dropping
    /// thread, from a plain drop, from a shared handle (only the last) and from another thread.
    #[test]
    fn the_open_lock_is_held_while_the_device_is_destroyed() {
        let Some(gpu) = gpu(GpuOptions::default()) else { return };
        let seen = watch(&gpu);
        drop(gpu);
        assert_eq!(*seen.lock(), [true], "a plain drop");
        assert!(!OPENING.is_owned_by_current_thread(), "released after a plain drop");

        let gpu = Gpu::standalone(&GpuOptions::default()).unwrap();
        let other = gpu.share();
        let seen = watch(&gpu);
        drop(gpu);
        assert!(seen.lock().is_empty(), "the device outlives the first of two handles");
        drop(other);
        assert_eq!(*seen.lock(), [true], "the last of two handles");

        let gpu = Gpu::standalone(&GpuOptions::default()).unwrap();
        let seen = watch(&gpu);
        let released = std::thread::spawn(move || {
            drop(gpu);
            !OPENING.is_owned_by_current_thread()
        });
        assert!(released.join().unwrap(), "released on the thread that dropped it");
        assert_eq!(*seen.lock(), [true], "a drop on another thread");

        let gpu = Gpu::standalone(&GpuOptions::default()).unwrap();
        let outer = OPENING.lock();
        drop(gpu);
        assert!(OPENING.is_owned_by_current_thread(), "a drop under the lock leaves it held");
        drop(outer);
        assert!(!OPENING.is_owned_by_current_thread());
    }

    /// Needs no adapter: one Instance per backend set, however often it is asked for.
    #[test]
    fn the_instance_cache_holds_one_instance_per_backend_set() {
        let held = |b: wgpu::Backends| INSTANCES.lock().iter().filter(|(k, _)| k.0 == b.bits()).count();
        for b in [wgpu::Backends::VULKAN, wgpu::Backends::VULKAN, wgpu::Backends::GL] {
            shared_instance(b, None);
        }
        assert_eq!((held(wgpu::Backends::VULKAN), held(wgpu::Backends::GL)), (1, 1));
    }

    /// A trailing buffer runs behind the next submission's work, and an upload-only submission leaves it.
    #[test]
    fn a_trailing_buffer_follows_the_next_submission_with_work() {
        let Some(gpu) = gpu(GpuOptions::default()) else { return };
        let usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST;
        let (a, b, c) = (gpu.buffer("a", 64, usage), gpu.buffer("b", 64, usage), gpu.buffer("c", 64, usage));
        let bytes: Vec<u8> = (0..64).map(|i| i as u8 ^ 0x5a).collect();
        gpu.write(&a, 0, &bytes);
        let mut t = gpu.encoder("trail");
        t.copy_buffer_to_buffer(&b, 0, &c, 0, 64);
        gpu.trail(t.finish());
        gpu.submit_locked(&mut gpu.uploads.lock(), None, false);
        assert!(gpu.uploads.lock().trailer.is_some(), "an upload-only submission sent the trailer");
        let mut enc = gpu.encoder("work");
        enc.copy_buffer_to_buffer(&a, 0, &b, 0, 64);
        let done = gpu.submit(enc);
        gpu.wait(Some(done)).unwrap();
        assert_eq!(gpu.read_vec(&c, &[(0, 64)]).unwrap(), bytes);
        assert!(gpu.uploads.lock().trailer.is_none());
    }

    /// The barrier is recorded exactly when the device can import, and not otherwise.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn the_barrier_is_recorded_only_on_a_device_that_imports() {
        let Some(on) = gpu(GpuOptions::default()) else { return };
        let done = on.submit_host_visible(on.encoder("empty"));
        on.wait(Some(done)).unwrap();
        assert_eq!(on.host_barriers_recorded(), u64::from(on.caps.host_import.is_some()));
        let Some(off) = gpu(GpuOptions { host_import: false, ..GpuOptions::default() }) else { return };
        let done = off.submit_host_visible(off.encoder("empty"));
        off.wait(Some(done)).unwrap();
        assert_eq!((off.host_visible_submits(), off.host_barriers_recorded()), (1, 0));
        off.check().unwrap();
    }

    /// With no raw encoder to record into, the device fails: reads of imported memory would be stale.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn a_barrier_that_cannot_be_recorded_fails_the_device() {
        let Some(gpu) = gpu(GpuOptions::default()) else { return };
        gpu.check().unwrap();
        assert!(gpu.finish_barrier(gpu.encoder("no raw encoder"), false).is_none());
        assert!(gpu.check().unwrap_err().contains("host-read barrier"));
        assert_eq!(gpu.host_barriers_recorded(), 0);
    }

    /// Needs no adapter: the Vulkan call itself is observed, which the counters above cannot do.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn the_host_read_barrier_command_is_issued_with_the_right_masks() {
        use ash::vk;
        type Seen = (vk::PipelineStageFlags, vk::PipelineStageFlags, u32, vk::AccessFlags, vk::AccessFlags);
        static SEEN: Mutex<Vec<Seen>> = Mutex::new(Vec::new());
        unsafe extern "system" fn record(_: vk::CommandBuffer, src: vk::PipelineStageFlags, dst: vk::PipelineStageFlags, _: vk::DependencyFlags, n: u32, m: *const vk::MemoryBarrier<'_>, _: u32, _: *const vk::BufferMemoryBarrier<'_>, _: u32, _: *const vk::ImageMemoryBarrier<'_>) {
            // SAFETY: the helper passes one memory barrier.
            let m = unsafe { &*m };
            SEEN.lock().push((src, dst, n, m.src_access_mask, m.dst_access_mask));
        }
        // SAFETY: every other entry stays a stub that panics if called.
        let device = unsafe { ash::Device::load_with(|n| if n.to_bytes() == b"vkCmdPipelineBarrier" { record as *const std::ffi::c_void } else { std::ptr::null() }, vk::Device::null()) };
        cmd_host_read_barrier(&device, vk::CommandBuffer::null());
        let stages = vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER;
        let writes = vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE;
        assert_eq!(*SEEN.lock(), [(stages, vk::PipelineStageFlags::HOST, 1, writes, vk::AccessFlags::HOST_READ)]);
    }
}

/// `pass.set_bind_group(index, group, &[])`, in one place. `ComputePass::set_bind_group` is generic, so each crate that calls it
/// compiles its own copy, and rustc's monomorphisation walk of that copy needs a stack of nearly 2 MB (a trait-solver
/// recursion through wgpu's dispatch types, in `vtable_entries`). The Linux nightly of 2026-10-27 overflows 1.5 MB on one call
/// and the Mac's codegen threads (2 MiB by default) on a crate that adds depth to it; only this crate pays it now.
#[inline(never)]
pub fn set_bind_group(pass: &mut wgpu::ComputePass<'_>, index: u32, group: &wgpu::BindGroup) {
    pass.set_bind_group(index, group, &[]);
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    fn info(name: &str, device_type: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo { name: name.into(), ..wgpu::AdapterInfo::new(device_type, wgpu::Backend::Vulkan) }
    }

    #[test]
    fn a_software_adapter_is_refused_unless_opted_in() {
        // GL types softpipe and swrast `Other`, so the name table catches them.
        for name in ["llvmpipe (LLVM 19.1.7, 256 bits)", "Lavapipe", "softpipe", "SwiftShader Device", "Mesa swrast", "Microsoft Basic Render Driver"] {
            for t in [wgpu::DeviceType::Cpu, wgpu::DeviceType::Other] {
                let lvp = info(name, t);
                let why = refuse_software(&lvp, false).unwrap_err();
                for hint in [name, "x-gpu=off", "raster = \"cpu\"", "SGI_GPU=software"] {
                    assert!(why.contains(hint), "{hint} missing from: {why}");
                }
                assert!(refuse_software(&lvp, true).is_ok(), "{name} {t:?}");
            }
        }
    }

    #[test]
    fn hardware_and_virtual_adapters_are_never_refused() {
        for t in [wgpu::DeviceType::DiscreteGpu, wgpu::DeviceType::IntegratedGpu, wgpu::DeviceType::VirtualGpu] {
            // A virtual GPU's name may mention the renderer behind it.
            assert!(refuse_software(&info("NVIDIA RTX 4090 llvmpipe", t), false).is_ok(), "{t:?}");
        }
        assert!(refuse_software(&info("Some Other GPU", wgpu::DeviceType::Other), false).is_ok());
    }

    #[test]
    fn sgi_gpu_software_is_the_only_opt_in() {
        let os = |v: &str| Some(std::ffi::OsString::from(v));
        assert_eq!(software_opt_in(false, None), Ok(false));
        assert_eq!(software_opt_in(true, None), Ok(true));
        for v in ["", "off", "OFF"] {
            assert_eq!((software_opt_in(false, os(v)), software_opt_in(true, os(v))), (Ok(false), Ok(true)), "{v:?}");
        }
        for v in ["software", "SOFTWARE", "Software"] {
            assert_eq!(software_opt_in(false, os(v)), Ok(true), "{v:?}");
        }
        for bad in ["hardware", "auto", "1"] {
            let why = software_opt_in(false, os(bad)).unwrap_err();
            assert!(why.contains(bad) && why.contains("software"), "{why}");
        }
    }

    /// With SGI_GPU=software set by the harness, a default open on a software-only host succeeds:
    /// `Gpu::new` itself reads the variable. (The refusal test above covers it unset.)
    #[test]
    fn sgi_gpu_software_opens_a_software_only_host() {
        if !std::env::var("SGI_GPU").is_ok_and(|v| v.eq_ignore_ascii_case("software")) {
            return eprintln!("skipped: SGI_GPU=software is not set");
        }
        let adapters = pollster::block_on(shared_instance(wgpu::Backends::all(), None).enumerate_adapters(wgpu::Backends::all()));
        if adapters.is_empty() || !adapters.iter().all(|a| is_software(&a.get_info())) {
            return eprintln!("skipped: the host has no adapter, or a hardware one");
        }
        let gpu = Gpu::standalone(&GpuOptions::default()).expect("opens");
        assert!(is_software(&gpu.adapter.get_info()), "{}", gpu.caps);
    }

    #[test]
    fn a_failure_the_display_retry_repeats_is_noted_once() {
        let mut f = Vec::new();
        note_failure(&mut f, "vulkan", " (with the window's display)", "refused");
        note_failure(&mut f, "vulkan", "", "refused");
        note_failure(&mut f, "gl", "", "refused");
        note_failure(&mut f, "gl", "", "no adapter");
        assert_eq!(f, ["vulkan (with the window's display): refused", "gl: refused", "gl: no adapter"]);
    }

    /// On a host whose only adapters are software, a default open fails with the refusal, once.
    #[test]
    fn a_default_open_where_only_software_exists_is_refused() {
        if std::env::var_os("SGI_GPU").is_some() {
            return eprintln!("skipped: SGI_GPU is set");
        }
        let adapters = pollster::block_on(shared_instance(wgpu::Backends::all(), None).enumerate_adapters(wgpu::Backends::all()));
        if adapters.is_empty() || !adapters.iter().all(|a| is_software(&a.get_info())) {
            return eprintln!("skipped: the host has no adapter, or a hardware one");
        }
        let why = Gpu::standalone(&GpuOptions::default()).err().expect("refused");
        assert!(why.contains("SGI_GPU=software"), "{why}");
    }

    /// An adapter short of the default limits opens to present, and no board's unit gets it.
    #[test]
    fn an_adapter_below_the_default_limits_presents_but_takes_no_board() {
        use crate::wgpu::{gate, test_gpu};
        if test_gpu::gpu().is_none() {
            return;
        }
        test_gpu::with_short_adapter(|| {
            let refused = |r: Result<Arc<Gpu>, String>| r.err().expect("refused");
            let why = refused(Gpu::new(&test_gpu::options(), Box::new(|_| {})));
            assert!(why.contains("the GPU raster cannot run on") && why.contains("test adapter"), "{why}");
            let why = refused(gate::open_raster_gpu(gate::RasterBoard::Impact, &test_gpu::options()));
            assert!(why.contains("GPU raster cannot run on"), "{why}");
            assert!(Gpu::standalone(&test_gpu::options()).expect("presents").caps.below_default.is_some());
        });
    }
}
