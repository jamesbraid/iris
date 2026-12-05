//! Android AAudio output.

use std::cell::UnsafeCell;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::null::Pacer;
#[cfg(target_os = "android")]
use super::Backend;
use super::{OutputRequest, Render, RenderInfo, StreamHandle};
use crate::format::{DeviceFormat, MAX_CHANNELS};
use crate::Error;

#[cfg(target_os = "android")]
#[link(name = "aaudio")]
unsafe extern "C" {
    fn AAudio_createStreamBuilder(builder: *mut *mut c_void) -> i32;
    fn AAudioStreamBuilder_delete(builder: *mut c_void) -> i32;
    fn AAudioStreamBuilder_setFormat(builder: *mut c_void, format: i32);
    fn AAudioStreamBuilder_setChannelCount(builder: *mut c_void, channels: i32);
    fn AAudioStreamBuilder_setPerformanceMode(builder: *mut c_void, mode: i32);
    fn AAudioStreamBuilder_setDataCallback(builder: *mut c_void, callback: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, i32) -> i32, data: *mut c_void);
    fn AAudioStreamBuilder_setErrorCallback(builder: *mut c_void, callback: unsafe extern "C" fn(*mut c_void, *mut c_void, i32), data: *mut c_void);
    fn AAudioStreamBuilder_openStream(builder: *mut c_void, stream: *mut *mut c_void) -> i32;
    fn AAudioStream_getSampleRate(stream: *mut c_void) -> i32;
    fn AAudioStream_getChannelCount(stream: *mut c_void) -> i32;
    fn AAudioStream_getFormat(stream: *mut c_void) -> i32;
    fn AAudioStream_getXRunCount(stream: *mut c_void) -> i32;
    fn AAudioStream_setBufferSizeInFrames(stream: *mut c_void, frames: i32) -> i32;
    fn AAudioStream_requestStart(stream: *mut c_void) -> i32;
    fn AAudioStream_requestStop(stream: *mut c_void) -> i32;
    fn AAudioStream_close(stream: *mut c_void) -> i32;
}

#[cfg(target_os = "android")]
const PCM_FLOAT: i32 = 2;
#[cfg(target_os = "android")]
const LOW_LATENCY: i32 = 12;
const RETRY: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(10);

// One runner owns one machine: mute and the latest output error are process-wide.
static MUTED: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());
struct OutputState {
    next_id: u64,
    errors: BTreeMap<u64, Option<String>>,
}
static OUTPUT_STATE: Mutex<OutputState> = Mutex::new(OutputState { next_id: 0, errors: BTreeMap::new() });

struct Registration(u64);
impl Registration {
    fn new() -> Self {
        let mut state = OUTPUT_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let id = state.next_id;
        state.next_id += 1;
        state.errors.insert(id, None);
        Self(id)
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        OUTPUT_STATE.lock().unwrap_or_else(|e| e.into_inner()).errors.remove(&self.0);
    }
}

pub fn set_muted(muted: bool) { MUTED.store(muted, Ordering::Release); }

pub fn output_error() -> Option<String> {
    OUTPUT_STATE.lock().unwrap_or_else(|e| e.into_inner()).errors.last_key_value()
        .and_then(|(_, error)| error.clone())
}

const START_IDLE: u8 = 0;
const START_COMMITTED: u8 = 1;
const CANCELLED: u8 = 2;

struct Output {
    id: u64,
    start: AtomicU8,
    active: AtomicBool,
    underruns: AtomicU64,
}
impl Output {
    fn new(id: u64) -> Self {
        Self { id, start: AtomicU8::new(START_IDLE), active: AtomicBool::new(false), underruns: AtomicU64::new(0) }
    }

    fn cancel(&self) {
        self.start.store(CANCELLED, Ordering::Release);
    }

    fn cancelled(&self) -> bool {
        self.start.load(Ordering::Acquire) == CANCELLED
    }

    // Once committed, let the native call finish under the driver's slot.
    fn commit_start(&self) -> bool {
        self.start.compare_exchange(START_IDLE, START_COMMITTED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    fn finish_start(&self) -> bool {
        self.start.compare_exchange(START_COMMITTED, START_IDLE, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    fn report_error(&self, error: Option<String>) {
        let mut state = OUTPUT_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if !self.cancelled() && let Some(entry) = state.errors.get_mut(&self.id) {
            *entry = error;
        }
    }
}

// A stopped session must retain its slot until any native close returns.
static OPTIONAL_DRIVER: AtomicBool = AtomicBool::new(false);
struct OptionalDriver;
impl OptionalDriver {
    fn acquire() -> Option<Self> {
        OPTIONAL_DRIVER.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok().map(|_| Self)
    }
}
impl Drop for OptionalDriver {
    fn drop(&mut self) {
        OPTIONAL_DRIVER.store(false, Ordering::Release);
    }
}

struct PacedRender {
    render: Box<dyn Render>,
    format: DeviceFormat,
    pacer: Option<Pacer>,
}

struct RenderSlot {
    claimed: AtomicBool,
    render: UnsafeCell<Option<PacedRender>>,
}

// A RenderClaim gives only one thread mutable access at a time.
unsafe impl Sync for RenderSlot {}

impl RenderSlot {
    fn new(render: PacedRender) -> Self {
        Self { claimed: AtomicBool::new(false), render: UnsafeCell::new(Some(render)) }
    }

    fn try_claim(&self) -> Option<RenderClaim<'_>> {
        self.claimed.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok().map(|_| RenderClaim(self))
    }

    fn claim(&self) -> RenderClaim<'_> {
        loop {
            if let Some(claim) = self.try_claim() { return claim; }
            thread::sleep(POLL);
        }
    }
}

struct RenderClaim<'a>(&'a RenderSlot);
impl RenderClaim<'_> {
    fn render(&mut self) -> &mut Option<PacedRender> {
        unsafe { &mut *self.0.render.get() }
    }
}
impl Drop for RenderClaim<'_> {
    fn drop(&mut self) {
        self.0.claimed.store(false, Ordering::Release);
    }
}

enum Rendering {
    Direct(UnsafeCell<Box<dyn Render>>),
    Deferred(Arc<RenderSlot>),
}

struct Callbacks {
    rendering: Rendering,
    output: Arc<Output>,
    channels: AtomicUsize,
    disconnected: AtomicBool,
    error_code: AtomicI32,
}

impl Callbacks {
    fn new(rendering: Rendering, output: Arc<Output>, channels: usize) -> Self {
        Self { rendering, output, channels: AtomicUsize::new(channels), disconnected: AtomicBool::new(false), error_code: AtomicI32::new(0) }
    }

    // The driver calls this before start or after close.
    fn configure(&self, format: DeviceFormat) {
        self.channels.store(format.channels, Ordering::Relaxed);
        if let Rendering::Direct(render) = &self.rendering {
            unsafe { (&mut *render.get()).configure(format); }
        }
    }

    fn activate(&self, format: DeviceFormat) {
        if let Rendering::Deferred(render) = &self.rendering {
            let mut claim = render.claim();
            if let Some(render) = claim.render() {
                if render.format != format {
                    render.render.configure(format);
                    render.format = format;
                }
                render.pacer = None;
            }
        }
        self.output.active.store(true, Ordering::Release);
    }
}

unsafe extern "C" fn render(_: *mut c_void, data: *mut c_void, samples: *mut c_void, frames: i32) -> i32 {
    if frames <= 0 { return 0; }
    let state = unsafe { &*(data.cast::<Callbacks>()) };
    let channels = state.channels.load(Ordering::Relaxed);
    let out = unsafe { std::slice::from_raw_parts_mut(samples.cast::<f32>(), frames as usize * channels) };
    let info = RenderInfo { device_delay: None, device_underruns: state.output.underruns.load(Ordering::Relaxed) };
    match &state.rendering {
        Rendering::Direct(render) => {
            // AAudio serializes data callbacks and drains them on close.
            unsafe { (&mut *render.get()).render(out, &info); }
        }
        Rendering::Deferred(render) => {
            if state.output.active.load(Ordering::Acquire) && !state.output.cancelled()
                && let Some(mut claim) = render.try_claim()
                && let Some(render) = claim.render()
            {
                render.render.render(out, &info);
            } else {
                out.fill(0.0);
            }
        }
    }
    if MUTED.load(Ordering::Acquire) { out.fill(0.0); }
    0
}

unsafe extern "C" fn error(_: *mut c_void, data: *mut c_void, code: i32) {
    let state = unsafe { &*(data.cast::<Callbacks>()) };
    state.error_code.store(code, Ordering::Relaxed);
    state.disconnected.store(true, Ordering::Release);
}

#[cfg(target_os = "android")]
struct Stream {
    raw: *mut c_void,
    start_attempted: bool,
}
#[cfg(target_os = "android")]
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            if self.start_attempted { AAudioStream_requestStop(self.raw); }
            AAudioStream_close(self.raw);
        }
    }
}

#[cfg(target_os = "android")]
fn open(request: &OutputRequest, state: &Callbacks) -> Result<(Stream, DeviceFormat), String> {
    let mut builder = std::ptr::null_mut();
    let rc = unsafe { AAudio_createStreamBuilder(&mut builder) };
    if rc < 0 { return Err(format!("create builder: {rc}")); }
    let data = std::ptr::from_ref(state).cast_mut().cast();
    unsafe {
        AAudioStreamBuilder_setFormat(builder, PCM_FLOAT);
        AAudioStreamBuilder_setChannelCount(builder, request.channels as i32);
        AAudioStreamBuilder_setPerformanceMode(builder, LOW_LATENCY);
        AAudioStreamBuilder_setDataCallback(builder, render, data);
        AAudioStreamBuilder_setErrorCallback(builder, error, data);
    }
    let mut stream = std::ptr::null_mut();
    let rc = unsafe { AAudioStreamBuilder_openStream(builder, &mut stream) };
    unsafe { AAudioStreamBuilder_delete(builder); }
    if rc < 0 { return Err(format!("open stream: {rc}")); }
    let stream = Stream { raw: stream, start_attempted: false };
    let rate = unsafe { AAudioStream_getSampleRate(stream.raw) };
    let channels = unsafe { AAudioStream_getChannelCount(stream.raw) };
    let format = unsafe { AAudioStream_getFormat(stream.raw) };
    if rate <= 0 || channels <= 0 || channels as usize > MAX_CHANNELS || format != PCM_FLOAT {
        return Err(format!("unsupported device format: {rate} Hz, {channels} channels, {format}"));
    }
    let format = DeviceFormat { rate: rate as u32, channels: channels as usize };
    if let Some(latency) = request.latency {
        let frames = (latency.as_secs_f64() * f64::from(format.rate)).round().clamp(1.0, i32::MAX as f64) as i32;
        unsafe { AAudioStream_setBufferSizeInFrames(stream.raw, frames); }
    }
    Ok((stream, format))
}

trait DeviceStream {
    fn start(&mut self) -> Result<(), String>;
    fn xruns(&self) -> i32;
}

#[cfg(target_os = "android")]
impl DeviceStream for Stream {
    fn start(&mut self) -> Result<(), String> {
        self.start_attempted = true;
        let rc = unsafe { AAudioStream_requestStart(self.raw) };
        if rc < 0 { return Err(format!("start stream: {rc}")); }
        Ok(())
    }

    fn xruns(&self) -> i32 {
        unsafe { AAudioStream_getXRunCount(self.raw) }
    }
}

fn wait_to_reopen(state: &Callbacks, format: DeviceFormat) {
    let mut pacer = match &state.rendering {
        Rendering::Direct(render) => Some((Pacer::new(format), render)),
        Rendering::Deferred(_) => None,
    };
    let until = Instant::now() + RETRY;
    while Instant::now() < until && !state.output.cancelled() {
        thread::sleep(POLL);
        if let Some((pacer, render)) = &mut pacer {
            let underruns = state.output.underruns.load(Ordering::Relaxed);
            unsafe { pacer.step(&mut **render.get(), underruns); }
        }
    }
}

type Ready = mpsc::SyncSender<Result<(), String>>;

fn drive<S: DeviceStream>(
    request: OutputRequest,
    state: Callbacks,
    mut ready: Option<Ready>,
    mut open: impl FnMut(&OutputRequest, &Callbacks) -> Result<(S, DeviceFormat), String>,
) {
    let state = Box::new(state);
    let output = &state.output;
    let mut format = DeviceFormat { rate: request.rate, channels: request.channels };
    while !output.cancelled() {
        state.disconnected.store(false, Ordering::Release);
        state.error_code.store(0, Ordering::Relaxed);
        let opened = open(&request, &state);
        if output.cancelled() { break; }

        let opened = match opened {
            Ok((mut stream, format)) => {
                state.configure(format);
                if !output.commit_start() { break; }
                let started = stream.start();
                if !output.finish_start() { break; }
                started.map(|()| (stream, format))
            }
            Err(e) => Err(e),
        };
        if output.cancelled() { break; }

        match opened {
            Ok((stream, device_format)) => {
                format = device_format;
                state.activate(format);
                output.report_error(None);
                let previous_underruns = output.underruns.load(Ordering::Relaxed);
                if let Some(ready) = ready.take() { let _ = ready.send(Ok(())); }
                while !output.cancelled() && !state.disconnected.load(Ordering::Acquire) {
                    let count = stream.xruns();
                    if count >= 0 {
                        output.underruns.store(previous_underruns.saturating_add(count as u64), Ordering::Relaxed);
                    }
                    thread::sleep(POLL);
                }
                output.active.store(false, Ordering::Release);
                if state.disconnected.load(Ordering::Acquire) {
                    output.report_error(Some(format!("AAudio stream error: {}", state.error_code.load(Ordering::Relaxed))));
                }
                drop(stream);
            }
            Err(e) => {
                if let Some(ready) = ready.take() {
                    let _ = ready.send(Err(e));
                    return;
                }
                output.report_error(Some(e));
                state.configure(format);
            }
        }
        if !output.cancelled() {
            wait_to_reopen(&state, format);
        }
    }
}

fn pace_until_stopped<S: DeviceStream>(
    output: Arc<Output>,
    request: OutputRequest,
    mut render: Box<dyn Render>,
    open: impl FnMut(&OutputRequest, &Callbacks) -> Result<(S, DeviceFormat), String> + Send + 'static,
) {
    let format = DeviceFormat { rate: request.rate, channels: request.channels };
    render.configure(format);
    let render = Arc::new(RenderSlot::new(PacedRender { render, format, pacer: None }));
    let mut opener = Some((request, open));
    while !output.cancelled() {
        if opener.is_some() && let Some(slot) = OptionalDriver::acquire() {
            let (request, open) = opener.take().unwrap();
            let driver_output = output.clone();
            let driver_render = render.clone();
            let worker = thread::Builder::new().name("iris-audio aaudio".into()).spawn(move || {
                let _slot = slot;
                let state = Callbacks::new(Rendering::Deferred(driver_render), driver_output, request.channels);
                drive(request, state, None, open);
            });
            if let Err(e) = worker {
                output.report_error(Some(e.to_string()));
            }
        }
        if !output.active.load(Ordering::Acquire)
            && let Some(mut claim) = render.try_claim()
            && !output.active.load(Ordering::Acquire)
            && let Some(render) = claim.render()
        {
            let pacer = render.pacer.get_or_insert_with(|| Pacer::new(render.format));
            pacer.step(&mut *render.render, output.underruns.load(Ordering::Relaxed));
        }
        thread::sleep(POLL);
    }
    // A blocked native call may outlive the renderer and its recording tap.
    let renderer = render.claim().render().take();
    drop(renderer);
}

#[cfg(target_os = "android")]
pub struct AAudioBackend;

struct Handle {
    output: Arc<Output>,
    thread: Option<JoinHandle<()>>,
    _registration: Registration,
}
impl StreamHandle for Handle {
    fn device(&self) -> String {
        if self.output.active.load(Ordering::Acquire) { "Android default output" } else { "no device yet" }.into()
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.output.cancel();
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

#[cfg(target_os = "android")]
impl Backend for AAudioBackend {
    fn name(&self) -> &'static str { "aaudio" }

    fn open_output(&self, request: &OutputRequest, render: Box<dyn Render>) -> Result<Box<dyn StreamHandle>, Error> {
        open_output(request, render, open)
    }
}

fn open_output<S: DeviceStream>(
    request: &OutputRequest,
    render: Box<dyn Render>,
    open: impl FnMut(&OutputRequest, &Callbacks) -> Result<(S, DeviceFormat), String> + Send + 'static,
) -> Result<Box<dyn StreamHandle>, Error> {
    if request.channels == 0 || request.channels > MAX_CHANNELS {
        return Err(Error::Config(format!("invalid channel count {}", request.channels)));
    }
    if request.null_fallback && request.rate == 0 {
        return Err(Error::Config("the fallback rate is 0".into()));
    }
    let request = request.clone();
    let registration = Registration::new();
    let output = Arc::new(Output::new(registration.0));
    let worker_output = output.clone();
    let (thread, ready) = if request.null_fallback {
        let thread = thread::Builder::new().name("iris-audio aaudio pacer".into())
            .spawn(move || pace_until_stopped(worker_output, request, render, open))?;
        (thread, None)
    } else {
        let (send, receive) = mpsc::sync_channel(1);
        let thread = thread::Builder::new().name("iris-audio aaudio".into()).spawn(move || {
            let state = Callbacks::new(Rendering::Direct(UnsafeCell::new(render)), worker_output, request.channels);
            drive(request, state, Some(send), open);
        })?;
        (thread, Some(receive))
    };
    let handle = Box::new(Handle { output, thread: Some(thread), _registration: registration });
    if let Some(ready) = ready {
        ready.recv().unwrap_or_else(|_| Err("audio thread stopped".into()))
            .map_err(|message| Error::Backend { backend: "aaudio", message })?;
    }
    Ok(handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct Signal(Arc<AtomicUsize>);
    impl Render for Signal {
        fn configure(&mut self, _: DeviceFormat) {}
        fn render(&mut self, out: &mut [f32], _: &RenderInfo) {
            self.0.fetch_add(out.len(), Ordering::Relaxed);
            out.fill(0.5);
        }
    }

    struct TrackFormat(Signal, mpsc::Sender<DeviceFormat>);
    impl Render for TrackFormat {
        fn configure(&mut self, format: DeviceFormat) {
            let _ = self.1.send(format);
        }
        fn render(&mut self, out: &mut [f32], info: &RenderInfo) {
            self.0.render(out, info);
        }
    }

    #[cfg(target_os = "android")]
    struct BlockingSignal {
        hold: Arc<AtomicBool>,
        entered: Arc<AtomicBool>,
        calls: Arc<AtomicUsize>,
    }
    #[cfg(target_os = "android")]
    impl Render for BlockingSignal {
        fn configure(&mut self, _: DeviceFormat) {}
        fn render(&mut self, out: &mut [f32], _: &RenderInfo) {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.entered.store(true, Ordering::Release);
            while self.hold.load(Ordering::Acquire) { std::thread::yield_now(); }
            out.fill(0.25);
        }
    }

    #[test]
    #[cfg(target_os = "android")]
    fn disconnect_closes_an_inflight_callback_before_reopen() {
        let _guard = TEST_LOCK.lock().unwrap();
        let hold = Arc::new(AtomicBool::new(true));
        let entered = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let signal = BlockingSignal { hold: hold.clone(), entered: entered.clone(), calls: calls.clone() };
        let state = Box::new(Callbacks::new(Rendering::Direct(UnsafeCell::new(Box::new(signal))), Arc::new(Output::new(0)), 2));
        let request = OutputRequest { name: "close test".into(), channels: 2, rate: 48000, latency: None, null_fallback: false };
        let data = std::ptr::from_ref(&*state).cast_mut().cast();
        let connect = || {
            let (mut stream, format) = open(&request, &state).unwrap();
            state.configure(format);
            stream.start().unwrap();
            stream
        };
        let stream = connect();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !entered.load(Ordering::Acquire) && Instant::now() < deadline { thread::sleep(POLL); }
        if !entered.load(Ordering::Acquire) {
            hold.store(false, Ordering::Release);
            drop(stream);
            panic!("AAudio did not call render");
        }
        unsafe { error(stream.raw, data, -899); }
        assert!(state.disconnected.load(Ordering::Acquire));
        assert_eq!(state.error_code.load(Ordering::Relaxed), -899);
        let release = thread::spawn(move || { thread::sleep(Duration::from_millis(100)); hold.store(false, Ordering::Release); });
        drop(stream);
        release.join().unwrap();
        let after_close = calls.load(Ordering::Relaxed);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(calls.load(Ordering::Relaxed), after_close);
        state.disconnected.store(false, Ordering::Release);
        let stream = connect();
        let deadline = Instant::now() + Duration::from_secs(3);
        while calls.load(Ordering::Relaxed) == after_close && Instant::now() < deadline { thread::sleep(POLL); }
        assert!(calls.load(Ordering::Relaxed) > after_close, "reopened stream did not render");
        drop(stream);
    }

    #[test]
    fn an_old_open_error_cannot_replace_a_new_sessions_error() {
        let _guard = TEST_LOCK.lock().unwrap();
        let old = Registration::new();
        let old_output = Output::new(old.0);
        let current = Registration::new();
        let current_output = Output::new(current.0);
        current_output.report_error(Some("current device failed".into()));
        old_output.report_error(Some("old open failed".into()));
        assert_eq!(output_error().as_deref(), Some("current device failed"));
        drop(old);
        old_output.report_error(None);
        assert_eq!(output_error().as_deref(), Some("current device failed"));
        drop(current);
        assert_eq!(output_error(), None);
    }

    const WAIT: Duration = Duration::from_secs(3);
    const FORMAT: DeviceFormat = DeviceFormat { rate: 48000, channels: 2 };

    fn request(null_fallback: bool) -> OutputRequest {
        OutputRequest { name: "startup test".into(), rate: FORMAT.rate, channels: FORMAT.channels, latency: None, null_fallback }
    }

    fn callback(state: *const Callbacks) -> [f32; 8] {
        let mut samples = [-1.0; 8];
        unsafe { render(std::ptr::null_mut(), state.cast_mut().cast(), samples.as_mut_ptr().cast(), 4); }
        samples
    }

    struct FakeStream {
        state: *const Callbacks,
        started: mpsc::Sender<()>,
        start_pending: Option<mpsc::Receiver<()>>,
        played: mpsc::SyncSender<[f32; 8]>,
        closed: mpsc::Sender<[f32; 8]>,
        close_pending: Option<mpsc::Receiver<()>>,
    }

    impl DeviceStream for FakeStream {
        fn start(&mut self) -> Result<(), String> {
            let _ = self.started.send(());
            if let Some(pending) = self.start_pending.take() {
                pending.recv().map_err(|_| "test cancelled".to_string())?;
            }
            Ok(())
        }

        fn xruns(&self) -> i32 {
            let samples = callback(self.state);
            if samples.iter().any(|&sample| sample != 0.0) { let _ = self.played.try_send(samples); }
            0
        }
    }

    impl Drop for FakeStream {
        fn drop(&mut self) {
            let data = self.state.cast_mut().cast();
            unsafe { error(std::ptr::null_mut(), data, -899); }
            let _ = self.closed.send(callback(self.state));
            if let Some(pending) = self.close_pending.take() {
                let _ = pending.recv();
            }
        }
    }

    #[test]
    fn optional_output_paces_while_starting_then_plays_on_the_device() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_muted(false);
        let frames = Arc::new(AtomicUsize::new(0));
        let (formats, configured) = mpsc::channel();
        let signal = TrackFormat(Signal(frames.clone()), formats);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release, pending) = mpsc::channel();
        let (played, playback) = mpsc::sync_channel(1);
        let (closed, close) = mpsc::channel();
        let (opened, output) = mpsc::channel();
        let start = thread::spawn(move || {
            let mut pending = Some(pending);
            let result = open_output(&request(true), Box::new(signal), move |_, state| {
                let device = FakeStream {
                    state,
                    started: entered_tx.clone(),
                    start_pending: pending.take(),
                    played: played.clone(),
                    closed: closed.clone(),
                    close_pending: None,
                };
                Ok((device, FORMAT))
            });
            let _ = opened.send(result);
        });
        entered_rx.recv_timeout(WAIT).unwrap();
        let result = output.recv_timeout(WAIT);
        if result.is_err() {
            drop(release);
            start.join().unwrap();
            panic!("optional output waited for the device to start");
        }
        let handle = result.unwrap().unwrap();
        assert_eq!(handle.device(), "no device yet");
        assert_eq!(configured.recv_timeout(WAIT).unwrap(), FORMAT);
        let deadline = Instant::now() + WAIT;
        while frames.load(Ordering::Relaxed) == 0 && Instant::now() < deadline { thread::sleep(POLL); }
        assert!(frames.load(Ordering::Relaxed) > 0, "fallback did not render while device startup was blocked");
        release.send(()).unwrap();
        assert_eq!(playback.recv_timeout(WAIT).unwrap(), [0.5; 8]);
        assert_eq!(handle.device(), "Android default output");
        assert_eq!(configured.try_recv(), Err(mpsc::TryRecvError::Empty), "unchanged format was reconfigured");
        drop(handle);
        assert_eq!(close.recv_timeout(WAIT).unwrap(), [0.0; 8]);
        assert_eq!(close.recv_timeout(WAIT), Err(mpsc::RecvTimeoutError::Disconnected));
        start.join().unwrap();
    }

    #[test]
    fn cancelling_blocked_open_does_not_accumulate_workers() {
        let _guard = TEST_LOCK.lock().unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release, pending) = mpsc::channel();
        let (played, _) = mpsc::sync_channel(1);
        let (closed, close) = mpsc::channel();
        let (started, starts) = mpsc::channel();
        let (stopped, stop) = mpsc::channel();
        let (cancel, cancel_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let handle = open_output(&request(true), Box::new(Signal(Arc::new(AtomicUsize::new(0)))), move |_, state| {
                entered_tx.send(()).unwrap();
                pending.recv().map_err(|_| "test cancelled".to_string())?;
                let device = FakeStream {
                    state,
                    started: started.clone(),
                    start_pending: None,
                    played: played.clone(),
                    closed: closed.clone(),
                    close_pending: None,
                };
                Ok((device, FORMAT))
            }).unwrap();
            cancel_rx.recv().unwrap();
            drop(handle);
            stopped.send(()).unwrap();
        });
        entered_rx.recv_timeout(WAIT).unwrap();
        cancel.send(()).unwrap();
        stop.recv_timeout(WAIT).expect("drop joined a blocked AAudio opener");
        worker.join().unwrap();
        let (opened, opens) = mpsc::channel();
        for _ in 0..12 {
            let opened = opened.clone();
            let frames = Arc::new(AtomicUsize::new(0));
            let replacement = open_output::<FakeStream>(&request(true), Box::new(Signal(frames.clone())), move |_, _| {
                opened.send(()).unwrap();
                Err("unexpected second opener".into())
            }).unwrap();
            let deadline = Instant::now() + WAIT;
            while frames.load(Ordering::Relaxed) == 0 && Instant::now() < deadline { thread::sleep(POLL); }
            assert!(frames.load(Ordering::Relaxed) > 0, "replacement did not pace while the driver slot was occupied");
            drop(replacement);
        }
        assert_eq!(opens.try_recv(), Err(mpsc::TryRecvError::Empty));
        release.send(()).unwrap();
        assert_eq!(close.recv_timeout(WAIT).unwrap(), [0.0; 8]);
        assert_eq!(close.recv_timeout(WAIT), Err(mpsc::RecvTimeoutError::Disconnected));
        assert_eq!(starts.try_recv(), Err(mpsc::TryRecvError::Disconnected), "a cancelled stream was started");
        let eligible = open_output::<FakeStream>(&request(true), Box::new(Signal(Arc::new(AtomicUsize::new(0)))), move |_, _| {
            let _ = opened.send(());
            Err("device unavailable".into())
        }).unwrap();
        opens.recv_timeout(WAIT).expect("late close did not make the driver slot available");
        drop(eligible);
    }

    #[test]
    fn cancellation_during_format_configuration_prevents_start() {
        struct WaitForCancel(mpsc::Sender<()>, mpsc::Receiver<()>);
        impl Render for WaitForCancel {
            fn configure(&mut self, _: DeviceFormat) {
                self.0.send(()).unwrap();
                self.1.recv().unwrap();
            }

            fn render(&mut self, out: &mut [f32], _: &RenderInfo) { out.fill(0.0); }
        }

        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (configuring, configured) = mpsc::channel();
        let (finish_configure, finish) = mpsc::channel();
        let (started, starts) = mpsc::channel();
        let (played, _) = mpsc::sync_channel(1);
        let (closed, close) = mpsc::channel();
        let registration = Registration::new();
        let output = Arc::new(Output::new(registration.0));
        let driver_output = output.clone();
        let driver = thread::spawn(move || {
            let render = Rendering::Direct(UnsafeCell::new(Box::new(WaitForCancel(configuring, finish))));
            let state = Callbacks::new(render, driver_output, FORMAT.channels);
            drive(request(false), state, None, |_, state| {
                let stream = FakeStream {
                    state,
                    started: started.clone(),
                    start_pending: None,
                    played: played.clone(),
                    closed: closed.clone(),
                    close_pending: None,
                };
                Ok((stream, FORMAT))
            });
        });

        configured.recv_timeout(WAIT).unwrap();
        output.cancel();
        finish_configure.send(()).unwrap();
        close.recv_timeout(WAIT).unwrap();
        driver.join().unwrap();
        assert_eq!(starts.try_recv(), Err(mpsc::TryRecvError::Disconnected), "cancellation won before start");
    }

    #[test]
    fn cancelling_committed_start_keeps_the_driver_until_close() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let frames = Arc::new(AtomicUsize::new(0));
        let (starting, starts) = mpsc::channel();
        let (finish_start, start_pending) = mpsc::channel();
        let (finish_close, close_pending) = mpsc::channel();
        let (played, playback) = mpsc::sync_channel(1);
        let (closed, close) = mpsc::channel();
        let signal = Signal(frames.clone());
        let mut start_pending = Some(start_pending);
        let mut close_pending = Some(close_pending);
        let handle = open_output(&request(true), Box::new(signal), move |_, state| {
            let stream = FakeStream {
                state,
                started: starting.clone(),
                start_pending: start_pending.take(),
                played: played.clone(),
                closed: closed.clone(),
                close_pending: close_pending.take(),
            };
            Ok((stream, FORMAT))
        }).unwrap();
        starts.recv_timeout(WAIT).unwrap();

        let (stopped, stop) = mpsc::channel();
        let owner = thread::spawn(move || {
            drop(handle);
            stopped.send(()).unwrap();
        });
        stop.recv_timeout(WAIT).expect("drop joined a committed AAudio start");
        owner.join().unwrap();
        let frames_at_stop = frames.load(Ordering::Relaxed);
        assert_eq!(close.try_recv(), Err(mpsc::TryRecvError::Empty));

        finish_start.send(()).unwrap();
        assert_eq!(close.recv_timeout(WAIT).unwrap(), [0.0; 8]);
        assert_eq!(playback.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert_eq!(frames.load(Ordering::Relaxed), frames_at_stop);

        let (opened, opens) = mpsc::channel();
        let replacement_frames = Arc::new(AtomicUsize::new(0));
        let replacement = open_output::<FakeStream>(&request(true), Box::new(Signal(replacement_frames.clone())), move |_, _| {
            let _ = opened.send(());
            Err("replacement device unavailable".into())
        }).unwrap();
        let deadline = Instant::now() + WAIT;
        while replacement_frames.load(Ordering::Relaxed) == 0 && Instant::now() < deadline { thread::sleep(POLL); }
        assert!(replacement_frames.load(Ordering::Relaxed) > 0, "replacement did not pace during close");
        assert_eq!(opens.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert_eq!(output_error(), None);

        finish_close.send(()).unwrap();
        assert_eq!(close.recv_timeout(WAIT), Err(mpsc::RecvTimeoutError::Disconnected));
        opens.recv_timeout(WAIT).expect("the driver slot was not released after close");
        drop(replacement);
    }

    #[test]
    fn required_output_returns_the_device_open_error() {
        let _guard = TEST_LOCK.lock().unwrap();
        let result = open_output::<FakeStream>(&request(false), Box::new(Signal(Arc::new(AtomicUsize::new(0)))), |_, _| {
            Err("open stream: -899".into())
        });
        assert!(matches!(result, Err(Error::Backend { backend: "aaudio", message }) if message == "open stream: -899"));
    }

    #[test]
    fn mute_drains_pcm_and_unmute_resumes_it() {
        let _guard = TEST_LOCK.lock().unwrap();
        let rendered = Arc::new(AtomicUsize::new(0));
        let state = Callbacks::new(Rendering::Direct(UnsafeCell::new(Box::new(Signal(rendered.clone())))), Arc::new(Output::new(0)), 2);
        let mut out = [0.0f32; 8];
        set_muted(true);
        unsafe { render(std::ptr::null_mut(), std::ptr::from_ref(&state).cast_mut().cast(), out.as_mut_ptr().cast(), 4); }
        assert_eq!(out, [0.0; 8]);
        assert_eq!(rendered.load(Ordering::Relaxed), 8);
        set_muted(false);
        unsafe { render(std::ptr::null_mut(), std::ptr::from_ref(&state).cast_mut().cast(), out.as_mut_ptr().cast(), 4); }
        assert_eq!(out, [0.5; 8]);
        assert_eq!(rendered.load(Ordering::Relaxed), 16);
    }
}
