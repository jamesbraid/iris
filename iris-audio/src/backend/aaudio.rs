//! Android AAudio output.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::null::Pacer;
use super::{Backend, OutputRequest, Render, RenderInfo, StreamHandle};
use crate::format::{DeviceFormat, MAX_CHANNELS};
use crate::Error;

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

const PCM_FLOAT: i32 = 2;
const LOW_LATENCY: i32 = 12;
const RETRY: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(10);

// One runner owns one machine: mute and the latest output error are process-wide.
static MUTED: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());
struct OutputState {
    streams: usize,
    error: Option<String>,
}
static OUTPUT_STATE: Mutex<OutputState> = Mutex::new(OutputState { streams: 0, error: None });

struct Registration;
impl Registration {
    fn new() -> Self {
        OUTPUT_STATE.lock().unwrap_or_else(|e| e.into_inner()).streams += 1;
        Self
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        let mut state = OUTPUT_STATE.lock().unwrap_or_else(|e| e.into_inner());
        state.streams -= 1;
        if state.streams == 0 { state.error = None; }
    }
}

pub fn set_muted(muted: bool) { MUTED.store(muted, Ordering::Release); }

pub fn output_error() -> Option<String> {
    OUTPUT_STATE.lock().unwrap_or_else(|e| e.into_inner()).error.clone()
}

fn report_error(error: Option<String>) {
    OUTPUT_STATE.lock().unwrap_or_else(|e| e.into_inner()).error = error;
}

struct Callbacks {
    render: UnsafeCell<Box<dyn Render>>,
    channels: usize,
    disconnected: AtomicBool,
    error_code: AtomicI32,
    underruns: AtomicU64,
}

unsafe extern "C" fn render(_: *mut c_void, data: *mut c_void, samples: *mut c_void, frames: i32) -> i32 {
    if frames <= 0 { return 0; }
    // AAudio serializes data callbacks; the owner only touches the renderer after close.
    let state = unsafe { &*(data.cast::<Callbacks>()) };
    let out = unsafe { std::slice::from_raw_parts_mut(samples.cast::<f32>(), frames as usize * state.channels) };
    let info = RenderInfo { device_delay: None, device_underruns: state.underruns.load(Ordering::Relaxed) };
    unsafe { (&mut *state.render.get()).render(out, &info) };
    if MUTED.load(Ordering::Acquire) { out.fill(0.0); }
    0
}

unsafe extern "C" fn error(_: *mut c_void, data: *mut c_void, code: i32) {
    let state = unsafe { &*(data.cast::<Callbacks>()) };
    state.error_code.store(code, Ordering::Relaxed);
    state.disconnected.store(true, Ordering::Release);
}

struct Stream(*mut c_void);
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { AAudioStream_requestStop(self.0); AAudioStream_close(self.0); }
    }
}

fn open(request: &OutputRequest, state: &mut Callbacks) -> Result<(Stream, DeviceFormat), String> {
    state.disconnected.store(false, Ordering::Release);
    state.error_code.store(0, Ordering::Relaxed);
    let mut builder = std::ptr::null_mut();
    let rc = unsafe { AAudio_createStreamBuilder(&mut builder) };
    if rc < 0 { return Err(format!("create builder: {rc}")); }
    let data = (state as *mut Callbacks).cast();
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
    let stream = Stream(stream);
    let rate = unsafe { AAudioStream_getSampleRate(stream.0) };
    let channels = unsafe { AAudioStream_getChannelCount(stream.0) };
    let format = unsafe { AAudioStream_getFormat(stream.0) };
    if rate <= 0 || channels <= 0 || channels as usize > MAX_CHANNELS || format != PCM_FLOAT {
        return Err(format!("unsupported device format: {rate} Hz, {channels} channels, {format}"));
    }
    let format = DeviceFormat { rate: rate as u32, channels: channels as usize };
    if let Some(latency) = request.latency {
        let frames = (latency.as_secs_f64() * f64::from(format.rate)).round().clamp(1.0, i32::MAX as f64) as i32;
        unsafe { AAudioStream_setBufferSizeInFrames(stream.0, frames); }
    }
    state.channels = format.channels;
    unsafe { (&mut *state.render.get()).configure(format); }
    let rc = unsafe { AAudioStream_requestStart(stream.0) };
    if rc < 0 { return Err(format!("start stream: {rc}")); }
    Ok((stream, format))
}

fn pace(state: &mut Callbacks, format: DeviceFormat, stop: &AtomicBool) {
    let mut pacer = Pacer::new(format);
    let until = Instant::now() + RETRY;
    while Instant::now() < until && !stop.load(Ordering::Acquire) {
        thread::sleep(POLL);
        let underruns = state.underruns.load(Ordering::Relaxed);
        unsafe { pacer.step(&mut **state.render.get(), underruns); }
    }
}

pub struct AAudioBackend;

struct Handle {
    stop: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    _registration: Registration,
}
impl StreamHandle for Handle {
    fn device(&self) -> String {
        if self.active.load(Ordering::Acquire) { "Android default output" } else { "no device yet" }.into()
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

impl Backend for AAudioBackend {
    fn name(&self) -> &'static str { "aaudio" }

    fn open_output(&self, request: &OutputRequest, render: Box<dyn Render>) -> Result<Box<dyn StreamHandle>, Error> {
        if request.channels == 0 || request.channels > MAX_CHANNELS {
            return Err(Error::Config(format!("invalid channel count {}", request.channels)));
        }
        let request = request.clone();
        let registration = Registration::new();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let active = Arc::new(AtomicBool::new(false));
        let thread_active = active.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new().name("iris-audio aaudio".into()).spawn(move || {
            let mut state = Box::new(Callbacks { render: UnsafeCell::new(render), channels: request.channels, disconnected: AtomicBool::new(false), error_code: AtomicI32::new(0), underruns: AtomicU64::new(0) });
            let mut first = true;
            let mut format = DeviceFormat { rate: request.rate, channels: request.channels };
            while !thread_stop.load(Ordering::Acquire) {
                match open(&request, &mut state) {
                    Ok((stream, device_format)) => {
                        format = device_format;
                        report_error(None);
                        thread_active.store(true, Ordering::Release);
                        let previous_underruns = state.underruns.load(Ordering::Relaxed);
                        if first { let _ = ready_tx.send(Ok(())); first = false; }
                        while !thread_stop.load(Ordering::Acquire) && !state.disconnected.load(Ordering::Acquire) {
                            let count = unsafe { AAudioStream_getXRunCount(stream.0) };
                            if count >= 0 { state.underruns.store(previous_underruns.saturating_add(count as u64), Ordering::Relaxed); }
                            thread::sleep(POLL);
                        }
                        thread_active.store(false, Ordering::Release);
                        if state.disconnected.load(Ordering::Acquire) {
                            report_error(Some(format!("AAudio stream error: {}", state.error_code.load(Ordering::Relaxed))));
                        }
                        drop(stream);
                        if !thread_stop.load(Ordering::Acquire) {
                            pace(&mut state, format, &thread_stop);
                        }
                    }
                    Err(e) if first && !request.null_fallback => {
                        report_error(Some(e.clone()));
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                    Err(e) => {
                        report_error(Some(e));
                        if first { let _ = ready_tx.send(Ok(())); first = false; }
                        unsafe { (&mut *state.render.get()).configure(format); }
                        pace(&mut state, format, &thread_stop);
                    }
                }
            }
        })?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Box::new(Handle { stop, active, thread: Some(thread), _registration: registration })),
            Ok(Err(message)) => { let _ = thread.join(); Err(Error::Backend { backend: "aaudio", message }) }
            Err(_) => { let _ = thread.join(); Err(Error::Backend { backend: "aaudio", message: "audio thread stopped".into() }) }
        }
    }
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

    struct BlockingSignal {
        hold: Arc<AtomicBool>,
        entered: Arc<AtomicBool>,
        calls: Arc<AtomicUsize>,
    }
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
    fn disconnect_closes_an_inflight_callback_before_reopen() {
        let _guard = TEST_LOCK.lock().unwrap();
        let hold = Arc::new(AtomicBool::new(true));
        let entered = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let signal = BlockingSignal { hold: hold.clone(), entered: entered.clone(), calls: calls.clone() };
        let mut state = Box::new(Callbacks { render: UnsafeCell::new(Box::new(signal)), channels: 2, disconnected: AtomicBool::new(false), error_code: AtomicI32::new(0), underruns: AtomicU64::new(0) });
        let request = OutputRequest { name: "close test".into(), channels: 2, rate: 48000, latency: None, null_fallback: false };
        let data = (&mut *state as *mut Callbacks).cast();
        let (stream, _) = open(&request, &mut state).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !entered.load(Ordering::Acquire) && Instant::now() < deadline { thread::sleep(POLL); }
        if !entered.load(Ordering::Acquire) {
            hold.store(false, Ordering::Release);
            drop(stream);
            panic!("AAudio did not call render");
        }
        unsafe { error(stream.0, data, -899); }
        assert!(state.disconnected.load(Ordering::Acquire));
        assert_eq!(state.error_code.load(Ordering::Relaxed), -899);
        let release = thread::spawn(move || { thread::sleep(Duration::from_millis(100)); hold.store(false, Ordering::Release); });
        drop(stream);
        release.join().unwrap();
        let after_close = calls.load(Ordering::Relaxed);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(calls.load(Ordering::Relaxed), after_close);
        let (stream, _) = open(&request, &mut state).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while calls.load(Ordering::Relaxed) == after_close && Instant::now() < deadline { thread::sleep(POLL); }
        assert!(calls.load(Ordering::Relaxed) > after_close, "reopened stream did not render");
        drop(stream);
    }

    #[test]
    fn dropping_the_last_stream_clears_its_error() {
        let _guard = TEST_LOCK.lock().unwrap();
        let request = OutputRequest { name: "error lifetime".into(), channels: 2, rate: 48000, latency: None, null_fallback: false };
        let handle = AAudioBackend.open_output(&request, Box::new(Signal(Arc::new(AtomicUsize::new(0))))).unwrap();
        let other = AAudioBackend.open_output(&request, Box::new(Signal(Arc::new(AtomicUsize::new(0))))).unwrap();
        report_error(Some("disconnected".into()));
        assert_eq!(output_error().as_deref(), Some("disconnected"));
        drop(handle);
        assert_eq!(output_error().as_deref(), Some("disconnected"));
        drop(other);
        assert_eq!(output_error(), None);
    }

    #[test]
    fn mute_drains_pcm_and_unmute_resumes_it() {
        let _guard = TEST_LOCK.lock().unwrap();
        let rendered = Arc::new(AtomicUsize::new(0));
        let mut state = Callbacks { render: UnsafeCell::new(Box::new(Signal(rendered.clone()))), channels: 2, disconnected: AtomicBool::new(false), error_code: AtomicI32::new(0), underruns: AtomicU64::new(0) };
        let mut out = [0.0f32; 8];
        set_muted(true);
        unsafe { render(std::ptr::null_mut(), (&mut state as *mut Callbacks).cast(), out.as_mut_ptr().cast(), 4); }
        assert_eq!(out, [0.0; 8]);
        assert_eq!(rendered.load(Ordering::Relaxed), 8);
        set_muted(false);
        unsafe { render(std::ptr::null_mut(), (&mut state as *mut Callbacks).cast(), out.as_mut_ptr().cast(), 4); }
        assert_eq!(out, [0.5; 8]);
        assert_eq!(rendered.load(Ordering::Relaxed), 16);
    }
}
