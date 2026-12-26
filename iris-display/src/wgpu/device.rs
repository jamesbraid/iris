//! The adapter, device and queue the boards share, with the limits the
//! raster kernels need and the errors wgpu reports asynchronously.

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;

/// The window system's display connection, when iris opens a window.
///
/// wgpu's GL backend binds an instance to an EGL display when it is created:
/// with none it takes Mesa's surfaceless platform, which computes but cannot
/// present, so a board's device could never draw the window. Vulkan, Metal
/// and DX12 ignore it. Headless and windowless CI runs never set it, and
/// their instances open without one, as before.
static DISPLAY: OnceLock<Arc<dyn wgpu::wgt::WgpuHasDisplayHandle>> = OnceLock::new();

/// Bind every instance opened from now on to `display`: the event loop's,
/// so the window's surface is on the same connection. Set it before the
/// machine is built, so a board's device can present. The first call wins.
pub fn set_display(display: impl wgpu::wgt::WgpuHasDisplayHandle) {
    let _ = DISPLAY.set(Arc::new(display));
}

/// One device opens at a time: Vulkan loaders before SDK 1.4.350 walk every instance's drivers in
/// vkGetDeviceProcAddr while another thread's vkEnumeratePhysicalDevices frees some of them.
static OPENING: Mutex<()> = Mutex::new(());
/// Kept for the life of the process, so the Vulkan drivers stay loaded: one NVIDIA driver could not
/// be loaded again after about 26 times.
static VULKAN: OnceLock<wgpu::Instance> = OnceLock::new();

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
    /// Prefer a software adapter (lavapipe, SwiftShader) when one exists:
    /// what CI runs the goldens on.
    pub software: bool,
}

impl Default for GpuOptions {
    fn default() -> Self {
        GpuOptions {
            backend: "auto".into(),
            high_performance: true,
            optional_features: true,
            software: false,
        }
    }
}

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
    /// The first of wgpu's default limits a raster unit may lean on that the
    /// adapter falls short of, as "name have < want", or a capability the
    /// units need that it lacks (indirect dispatch); `None` on an adapter
    /// that has it all. The device opens either way (a window only draws a
    /// quad), but a board's GPU raster is written against the defaults and
    /// refuses one that does not (`gate::check_device`). Limits that
    /// bound only what a render pipeline passes between its stages are left
    /// out: the raster units are compute kernels, and the scan-out and the
    /// window pass a texture coordinate.
    pub below_default: Option<String>,
}

impl fmt::Display for Caps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} {} ({:?}, {}) storage {} MiB buffer {} MiB groups {} subgroups {} int64 {} int64-atomics {} timestamps {}",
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
        )
    }
}

/// One GPU for the process. Boards hold an `Arc<Gpu>`; they share the
/// queue, so work submitted by two boards is ordered by submission.
pub struct Gpu {
    /// The instance and adapter the device came from: a window's surface
    /// for presenting has to come from the same instance, and the adapter
    /// says whether it can present to it (`wgpu/present.rs`).
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub caps: Caps,
    /// The first asynchronous error (validation outside an error scope, or
    /// device loss). Checked by `check()`; a kernel bug shows up here.
    error: Arc<Mutex<Option<String>>>,
    /// Set once `error` holds one: `check()` runs on every primitive a
    /// board queues and reads only this until something has failed.
    failed: Arc<std::sync::atomic::AtomicBool>,
    /// Set once the device is lost or a wait timed out: nothing waits on it after that.
    dead: Arc<std::sync::atomic::AtomicBool>,
    /// Writes waiting for the next submission (`write`).
    uploads: Mutex<Uploads>,
    /// How long a wait gives this GPU (`wait_limit`).
    pub(super) limit: Duration,
}

/// How long a wait gives a GPU before it counts as hung. Our choices, not a driver's. A software
/// renderer may compile kernels at their first draw: IMPACT's took lavapipe up to 79 seconds.
fn wait_limit(device: wgpu::DeviceType) -> Duration {
    Duration::from_secs(if device == wgpu::DeviceType::Cpu { 300 } else { 30 })
}

/// The writes queued by `Gpu::write` and `Gpu::write_texture`: copies out
/// of a fixed ring of staging buffers, recorded into one encoder that the
/// next `Gpu::submit` sends ahead of its own work.
///
/// The ring is allocated with the device, sized so a batch's worst case
/// fits one slot. A slot is written while mapped, unmapped by the
/// submission that copies out of it, and mapped again once that submission
/// completes. A writer that finds every slot in use adds one, which stays:
/// nothing is ever freed and allocated again.
///
/// `Queue::write_buffer` and `write_texture` create a fresh mappable
/// staging buffer for every call. On Vulkan that memory is CPU-visible
/// VRAM, freed when the submission completes and allocated again by the
/// next write, and the kernel's placement of each new buffer in the small
/// visible window dominated the profile of a draw-heavy session (40% of
/// all samples).
struct Uploads {
    slots: Vec<UploadSlot>,
    /// The slot being written.
    cur: usize,
    encoder: Option<wgpu::CommandEncoder>,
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

    /// Store `bytes` at `at` of the mapped slot. Losing the device takes the mapping away.
    fn store(&self, at: u64, bytes: &[u8]) -> Result<(), String> {
        if self.ptr.is_null() {
            let mut range = self.buffer.slice(at..at + bytes.len() as u64).get_mapped_range_mut().map_err(|e| format!("write an upload slot: {e}"))?;
            range.copy_from_slice(bytes);
        } else {
            // SAFETY: reserve() handed out [at, at + len) inside the slot,
            // which no submission in flight reads.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.ptr.add(at as usize), bytes.len()) };
        }
        Ok(())
    }
}

impl Uploads {
    fn new(device: &wgpu::Device) -> Uploads {
        let slots = (0..UPLOAD_SLOTS).map(|i| UploadSlot::new(device, i)).collect();
        Uploads { slots, cur: 0, encoder: None }
    }

    /// Room for `len` bytes (at most a slot): the slot and offset to write
    /// at. Moves to the next slot when the current one is full, and waits
    /// for it when it is still in flight.
    /// `bulk`: this write has already submitted part of itself, so slots
    /// in flight are its own and coming back; wait for one rather than
    /// grow the ring for a one-off large upload. None when the device has
    /// failed or hangs: its slots never come back.
    fn reserve(&mut self, gpu: &Gpu, len: u64, bulk: &mut bool) -> Option<(usize, u64)> {
        assert!(len <= UPLOAD_SLOT_BYTES, "an upload piece larger than a slot");
        loop {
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
                gpu.submit_locked(self, None);
                *bulk = true;
            } else if gpu.check().is_err() {
                return None;
            } else if *bulk {
                // A slow GPU may give a slot back without finishing everything in time.
                let back = |s: &UploadSlot| s.ready.load(std::sync::atomic::Ordering::Acquire);
                if gpu.poll_wait(None).is_err() && !self.slots.iter().any(back) {
                    gpu.give_up("wait for an upload slot");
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

impl Drop for Gpu {
    /// The upload ring's host memory is ours to free, once the GPU is done
    /// with it.
    fn drop(&mut self) {
        if !self.drain() {
            // Dropping the queue waits for the GPU too, with no limit, so it leaks as well.
            std::mem::forget(self.queue.clone());
            return;
        }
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
    /// backend gave when none works.
    pub fn new(opts: &GpuOptions) -> Result<Arc<Gpu>, String> {
        // A test run that leaves the GPU to another job (CI's plain test
        // jobs): every device open fails, so each GPU test skips.
        if iris_env::TEST_GPU.get().is_some_and(|m| m.eq_ignore_ascii_case("skip")) {
            return Err("IRIS_TEST_GPU=skip".into());
        }
        let _opening = OPENING.lock();
        #[cfg(windows)]
        load_warp_override();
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
            for display in DISPLAY.get().map(Some).into_iter().chain([None]) {
                match Self::open(backends, opts, display) {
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
                        failures.push(format!("{name}{how}: {e}"));
                    }
                }
            }
        }
        Err(format!("no usable GPU for backend={}: {}", opts.backend, failures.join("; ")))
    }

    fn open(backends: wgpu::Backends, opts: &GpuOptions, display: Option<&Arc<dyn wgpu::wgt::WgpuHasDisplayHandle>>) -> Result<Arc<Gpu>, String> {
        // The rest of wgpu's environment applies as well: the instance flags
        // (WGPU_DEBUG, WGPU_VALIDATION, ...) and the backend options
        // (WGPU_GL_FENCE_BEHAVIOR, WGPU_GLES_MINOR_VERSION, WGPU_DX12_COMPILER, ...).
        let mut desc = match display {
            Some(d) => wgpu::InstanceDescriptor::new_with_display_handle(Box::new(d.clone())),
            None => wgpu::InstanceDescriptor::new_without_display_handle(),
        };
        // No object names by default: naming reads the Vulkan loader's driver list, which another
        // thread's open edits. WGPU_DEBUG=1 turns them back on.
        desc.flags.remove(wgpu::InstanceFlags::DEBUG);
        let mut desc = desc.with_env();
        desc.backends = backends;
        let instance = wgpu::Instance::new(desc);
        // `IRIS_WGPU_ADAPTER`: the first of this backend's adapters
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
            return Self::open_adapter(instance, adapter, opts);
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
        Self::open_adapter(instance, adapter, opts)
    }

    fn open_adapter(instance: wgpu::Instance, adapter: wgpu::Adapter, opts: &GpuOptions) -> Result<Arc<Gpu>, String> {
        let info = adapter.get_info();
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
        let mut required = wgpu::Limits::default().or_worse_values_from(&limits);
        required.max_storage_buffer_binding_size = limits.max_storage_buffer_binding_size;
        required.max_buffer_size = limits.max_buffer_size;
        required.max_storage_buffers_per_shader_stage =
            limits.max_storage_buffers_per_shader_stage.min(16).max(required.max_storage_buffers_per_shader_stage);
        required.max_compute_workgroups_per_dimension = limits.max_compute_workgroups_per_dimension;
        required.max_compute_invocations_per_workgroup = limits.max_compute_invocations_per_workgroup;
        required.max_compute_workgroup_storage_size = limits.max_compute_workgroup_storage_size;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("IRIS wgpu raster"),
            required_features: features,
            required_limits: required,
            // Small blocks for what is suballocated: the default (256 MiB
            // of device memory, 64 MiB of mappable memory a block) more than
            // doubled what a board took. Large buffers (a board's memory)
            // get blocks of their own either way.
            memory_hints: wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: (4 << 20)..(32 << 20) },
            ..Default::default()
        }))
        .map_err(|e| format!("request device on {}: {e}", info.name))?;

        let error = Arc::new(Mutex::new(None));
        let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (sink, flag) = (Arc::clone(&error), Arc::clone(&failed));
        device.on_uncaptured_error(Arc::new(move |e| {
            let msg = format!("wgpu error: {e}");
            log::error!("{msg}");
            sink.lock().get_or_insert(msg);
            flag.store(true, std::sync::atomic::Ordering::Release);
        }));
        let dead = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (sink, flag, gone) = (Arc::clone(&error), Arc::clone(&failed), Arc::clone(&dead));
        device.set_device_lost_callback(move |reason, msg| {
            let msg = format!("wgpu device lost ({reason:?}): {msg}");
            log::error!("{msg}");
            sink.lock().get_or_insert(msg);
            flag.store(true, std::sync::atomic::Ordering::Release);
            gone.store(true, std::sync::atomic::Ordering::Release);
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
        };
        if caps.backend == wgpu::Backend::Vulkan {
            VULKAN.get_or_init(|| instance.clone());
        }
        let uploads = Mutex::new(Uploads::new(&device));
        let limit = wait_limit(info.device_type);
        Ok(Arc::new(Gpu { instance, adapter, device, queue, caps, error, failed, dead, uploads, limit }))
    }

    /// The first asynchronous error, if any. Kernels that misbehave are
    /// reported here, not at the call that queued them.
    pub fn check(&self) -> Result<(), String> {
        if !self.failed.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        match self.error.lock().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Configure `surface` for this device. wgpu waits for the queue to
    /// drain first and fails the configure if another thread submitted
    /// meanwhile (a board's raster thread does, all the time), so the
    /// uploads lock that every submission takes is held across it. A
    /// failure is the surface's, returned here: an uncaptured one would
    /// stay in [`Gpu::check`] and fail every board on the device after it.
    /// Only a GPU that hangs does that.
    pub fn configure_surface(&self, surface: &wgpu::Surface<'_>, config: &wgpu::SurfaceConfiguration) -> Result<(), String> {
        let _submits = self.hold_submits()?;
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        surface.configure(&self.device, config);
        match pollster::block_on(scope.pop()) {
            Some(e) => Err(format!("configure surface {}x{}: {e}", config.width, config.height)),
            None => Ok(()),
        }
    }

    /// Keep submissions out and drain the queue, as wgpu's own wait for it has no limit.
    fn hold_submits(&self) -> Result<parking_lot::MutexGuard<'_, Uploads>, String> {
        let submits = self.uploads.lock();
        if !self.drain() {
            self.check()?;
        }
        Ok(submits)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn inject_device_loss(&self, message: &str) {
        self.fail(format!("wgpu device lost (test): {message}"));
    }

    /// Latch `error` for [`Gpu::check`], unless an earlier one is there.
    fn fail(&self, error: String) {
        self.error.lock().get_or_insert(error);
        self.failed.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Submit one command buffer, after the writes queued so far.
    pub fn submit(&self, encoder: wgpu::CommandEncoder) -> wgpu::SubmissionIndex {
        let mut u = self.uploads.lock();
        let index = self.submit_locked(&mut u, Some(encoder));
        drop(u);
        // The ring's slots come back as their maps complete, which a poll
        // reports.
        self.poll();
        index
    }

    /// Submit the queued writes and then `encoder`; unmap the slots the
    /// writes used and map them again behind the submission.
    fn submit_locked(&self, u: &mut Uploads, encoder: Option<wgpu::CommandEncoder>) -> wgpu::SubmissionIndex {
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
        let index = self.queue.submit(up.into_iter().chain(encoder.map(|e| e.finish())));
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

    /// Queue a write of `bytes` at `offset` of `target`, as
    /// `Queue::write_buffer` does: it lands before the work of the next
    /// `submit`. Offset and length must be multiples of 4. On a lost device
    /// it writes nothing; `check` reports the loss.
    pub fn write(&self, target: &wgpu::Buffer, offset: u64, bytes: &[u8]) {
        let mut u = self.uploads.lock();
        let mut bulk = false;
        for (i, piece) in bytes.chunks(UPLOAD_SLOT_BYTES as usize).enumerate() {
            let Some((slot, at)) = u.reserve(self, piece.len() as u64, &mut bulk) else { return };
            let buffer = u.slots[slot].buffer.clone();
            if let Err(e) = u.slots[slot].store(at, piece) {
                return self.fail(e);
            }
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
                if let Err(e) = u.slots[slot].store(at + r as u64 * pitch, bytemuck::cast_slice(src)) {
                    return self.fail(e);
                }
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
        let waited = self.poll_wait(submission);
        if matches!(waited, Err(wgpu::PollError::Timeout)) {
            self.give_up("wait for GPU");
        }
        // wgpu cannot wait for a submission it refused (a pipeline that
        // failed to build, a lost device); the error that refused it is
        // the one to report.
        self.check()?;
        waited.map_err(|e| format!("wait for GPU: {e}"))
    }

    fn poll_wait(&self, submission: Option<wgpu::SubmissionIndex>) -> Result<(), wgpu::PollError> {
        // wgpu panics when it waits on a lost Vulkan device.
        if self.dead.load(std::sync::atomic::Ordering::Acquire) {
            return Err(wgpu::PollError::Timeout);
        }
        self.device.poll(wgpu::PollType::Wait { submission_index: submission, timeout: Some(self.limit) }).map(|_| ())
    }

    /// The GPU did not finish in time while iris was `doing` this.
    fn give_up(&self, doing: &str) {
        self.fail(format!("{doing}: {}", wgpu::PollError::Timeout));
        self.dead.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Wait for all work. False when the GPU may still use what the caller
    /// is about to free, which then has to leak.
    pub(super) fn drain(&self) -> bool {
        let _ = self.wait(None);
        !self.dead.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Let callbacks run without blocking. `Device::poll` would panic on a
    /// loss it meets; this only calls the device lost callback.
    pub fn poll(&self) {
        self.instance.poll_all(false);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wgpu::test_gpu;

    /// A process that opens and drops devices keeps finding the GPU. Only NVIDIA's Vulkan driver ever lost it.
    #[test]
    fn many_opens_in_turn_keep_finding_the_gpu() {
        let Some(first) = test_gpu::gpu() else { return };
        let adapter = first.caps.adapter.clone();
        drop(first);
        for i in 2..=40 {
            let gpu = test_gpu::gpu().unwrap_or_else(|| panic!("open {i} found none"));
            assert_eq!(gpu.caps.adapter, adapter, "open {i}");
        }
    }

    #[test]
    fn a_software_renderer_gets_time_to_compile_at_the_first_draw() {
        assert!(wait_limit(wgpu::DeviceType::Cpu) > Duration::from_secs(79));
        assert_eq!(wait_limit(wgpu::DeviceType::DiscreteGpu), Duration::from_secs(30));
    }

    /// What `f` returns: a hang in it fails the test instead of stopping the run.
    fn returns<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        let value = rx.recv_timeout(Duration::from_secs(20)).expect("no return");
        thread.join().unwrap();
        value
    }

    /// Run `f` on `gpu` and drop it: that has to return, and `check` to report `error`.
    fn returns_and_reports(gpu: Arc<Gpu>, error: &str, f: impl FnOnce(&Arc<Gpu>) + Send + 'static) {
        let reported = returns(move || {
            f(&gpu);
            let reported = gpu.check();
            drop(gpu);
            reported
        });
        let reported = reported.unwrap_err();
        assert!(reported.contains(error), "{reported}");
    }

    fn lost() -> Option<Arc<Gpu>> {
        let gpu = test_gpu::gpu()?;
        gpu.device.destroy();
        gpu.poll();
        assert!(gpu.dead.load(std::sync::atomic::Ordering::Acquire));
        Some(gpu)
    }

    /// The next piece of a large write whose own slots are all in flight.
    fn wait_for_a_slot(gpu: &Gpu, u: &mut Uploads) -> bool {
        u.slots.iter_mut().for_each(|s| s.mapped = false);
        u.reserve(gpu, 4, &mut true).is_some()
    }

    #[test]
    fn a_write_to_a_lost_device_returns_and_is_reported() {
        let Some(gpu) = lost() else { return };
        let target = gpu.buffer("target", 4, wgpu::BufferUsages::COPY_DST);
        returns_and_reports(gpu, "lost", move |gpu| gpu.write(&target, 0, &[0; 4]));
    }

    #[test]
    fn a_write_waiting_for_slots_on_a_lost_device_returns() {
        let Some(gpu) = lost() else { return };
        returns_and_reports(gpu, "lost", |gpu| assert!(!wait_for_a_slot(gpu, &mut gpu.uploads.lock())));
    }

    /// Polling a lost Vulkan device can panic, so a wait must not. A poll would run the callback.
    #[test]
    fn a_wait_on_a_lost_device_does_not_poll_it() {
        let Some(gpu) = test_gpu::gpu() else { return };
        gpu.inject_device_loss("not polled");
        gpu.dead.store(true, std::sync::atomic::Ordering::Release);
        let polled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&polled);
        gpu.on_done(move || flag.store(true, std::sync::atomic::Ordering::Release));
        assert!(gpu.wait(None).unwrap_err().contains("not polled"));
        assert!(!gpu.drain());
        assert!(!polled.load(std::sync::atomic::Ordering::Acquire));
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    mod hung {
        use ash::vk;

        use super::*;
        use crate::wgpu::host::HostBuffer;

        /// Work the GPU cannot start before the test lets it, as if it hung.
        struct Hold {
            /// Keeps `device` alive for the release on drop.
            _owner: wgpu::Device,
            device: ash::Device,
            semaphore: vk::Semaphore,
        }

        impl Hold {
            /// None off Vulkan.
            fn new(gpu: &Gpu) -> Option<Hold> {
                let mut kind = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
                let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
                // SAFETY: a semaphore of our own on a live device.
                unsafe {
                    let device = gpu.device.as_hal::<wgpu::hal::api::Vulkan>()?.raw_device().clone();
                    let semaphore = device.create_semaphore(&info, None).unwrap();
                    Some(Hold { _owner: gpu.device.clone(), device, semaphore })
                }
            }

            /// Hold the next submission until `release(value)`.
            fn next_submit(&self, gpu: &Gpu, value: u64) {
                // SAFETY: the semaphore is never destroyed.
                let queue = unsafe { gpu.queue.as_hal::<wgpu::hal::api::Vulkan>() }.unwrap();
                queue.add_wait_semaphore(self.semaphore, Some(value), vk::PipelineStageFlags::TOP_OF_PIPE);
            }

            fn release(&self, value: u64) {
                // SAFETY: `_owner` keeps the device, and the semaphore is never destroyed.
                unsafe { self.device.signal_semaphore(&vk::SemaphoreSignalInfo::default().semaphore(self.semaphore).value(value)) }.unwrap();
            }
        }

        impl Drop for Hold {
            fn drop(&mut self) {
                self.release(9);
            }
        }

        fn gpu(limit: Duration) -> Option<(Arc<Gpu>, Hold)> {
            let mut gpu = test_gpu::gpu()?;
            Arc::get_mut(&mut gpu).unwrap().limit = limit;
            let hold = Hold::new(&gpu);
            if hold.is_none() {
                eprintln!("skipped: only Vulkan can hold the GPU, not {:?}", gpu.caps.backend);
            }
            Some((gpu, hold?))
        }

        fn hung() -> Option<(Arc<Gpu>, Hold)> {
            let (gpu, hold) = gpu(Duration::from_millis(100))?;
            hold.next_submit(&gpu, 1);
            gpu.submit(gpu.encoder("held"));
            Some((gpu, hold))
        }

        #[test]
        fn a_write_waiting_for_slots_returns() {
            let Some((gpu, _hold)) = hung() else { return };
            returns_and_reports(gpu, "wait for an upload slot", |gpu| assert!(!wait_for_a_slot(gpu, &mut gpu.uploads.lock())));
        }

        #[test]
        fn configuring_a_surface_returns() {
            let Some((gpu, _hold)) = hung() else { return };
            returns_and_reports(gpu, "wait for GPU", |gpu| assert!(gpu.hold_submits().is_err()));
        }

        /// 400 buffers that each waited out the limit would take 40 seconds.
        #[test]
        fn dropping_a_board_waits_once() {
            let Some((gpu, _hold)) = hung() else { return };
            let buffers: Vec<_> = (0..400).map(|_| HostBuffer::new(&gpu, "host", 4, wgpu::BufferUsages::COPY_SRC)).collect();
            returns_and_reports(gpu, "wait for GPU", move |gpu| {
                drop(buffers);
                let _ = gpu.wait(None);
            });
        }

        #[test]
        fn a_slot_that_comes_back_during_a_timed_out_wait_is_used() {
            let Some((gpu, hold)) = gpu(Duration::from_secs(2)) else { return };
            returns(move || {
                let mut u = gpu.uploads.lock();
                u.reserve(&gpu, 4, &mut false).unwrap();
                hold.next_submit(&gpu, 1);
                gpu.submit_locked(&mut u, None);
                // Stands in for the slot's own callback. It runs in the next poll, the one that times out on
                // the held work.
                let ready = Arc::clone(&u.slots[u.cur].ready);
                let idle = gpu.buffer("idle", 4, wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
                idle.slice(..).map_async(wgpu::MapMode::Read, move |_| ready.store(true, std::sync::atomic::Ordering::Release));
                assert!(wait_for_a_slot(&gpu, &mut u));
                drop(u);
                hold.release(1);
                assert!(gpu.hold_submits().is_ok(), "the device was failed");
            });
        }
    }
}
