//! A stand-in for AAudio where there is none, for the backend's tests.

#![allow(non_snake_case, non_camel_case_types)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

pub enum AAudioStreamBuilder {}
pub enum AAudioStream {}

pub const AAUDIO_OK: i32 = 0;
pub const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
pub const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
pub const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
pub const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
pub const AAUDIO_USAGE_GAME: i32 = 14;
pub const AAUDIO_CALLBACK_RESULT_CONTINUE: i32 = 0;
pub const AAUDIO_STREAM_STATE_DISCONNECTED: i32 = 13;

pub type DataCallback = unsafe extern "C" fn(*mut AAudioStream, *mut c_void, *mut c_void, i32) -> i32;
pub type ErrorCallback = unsafe extern "C" fn(*mut AAudioStream, *mut c_void, i32);

static HELD: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicBool = AtomicBool::new(false);
static INSIDE: AtomicUsize = AtomicUsize::new(0);

/// Keep `openStream` from returning.
pub fn hold(on: bool) {
    HELD.store(on, Relaxed);
}

/// How many calls to `openStream` are being kept.
pub fn held() -> usize {
    INSIDE.load(Relaxed)
}

/// Make `openStream` fail.
pub fn refuse(on: bool) {
    REFUSED.store(on, Relaxed);
}

pub unsafe fn AAudio_createStreamBuilder(_: *mut *mut AAudioStreamBuilder) -> i32 { 0 }
pub unsafe fn AAudioStreamBuilder_setDirection(_: *mut AAudioStreamBuilder, _: i32) {}
pub unsafe fn AAudioStreamBuilder_setSharingMode(_: *mut AAudioStreamBuilder, _: i32) {}
pub unsafe fn AAudioStreamBuilder_setPerformanceMode(_: *mut AAudioStreamBuilder, _: i32) {}
pub unsafe fn AAudioStreamBuilder_setFormat(_: *mut AAudioStreamBuilder, _: i32) {}
pub unsafe fn AAudioStreamBuilder_setChannelCount(_: *mut AAudioStreamBuilder, _: i32) {}
pub unsafe fn AAudioStreamBuilder_setUsage(_: *mut AAudioStreamBuilder, _: i32) {}
pub unsafe fn AAudioStreamBuilder_setDataCallback(_: *mut AAudioStreamBuilder, _: DataCallback, _: *mut c_void) {}
pub unsafe fn AAudioStreamBuilder_setErrorCallback(_: *mut AAudioStreamBuilder, _: ErrorCallback, _: *mut c_void) {}
pub unsafe fn AAudioStreamBuilder_openStream(_: *mut AAudioStreamBuilder, _: *mut *mut AAudioStream) -> i32 {
    if HELD.load(Relaxed) {
        INSIDE.fetch_add(1, Relaxed);
        while HELD.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        INSIDE.fetch_sub(1, Relaxed);
    }
    if REFUSED.load(Relaxed) { -1 } else { AAUDIO_OK }
}
pub unsafe fn AAudioStreamBuilder_delete(_: *mut AAudioStreamBuilder) -> i32 { 0 }
pub unsafe fn AAudioStream_getSampleRate(_: *mut AAudioStream) -> i32 { 48000 }
pub unsafe fn AAudioStream_getChannelCount(_: *mut AAudioStream) -> i32 { 2 }
pub unsafe fn AAudioStream_getFormat(_: *mut AAudioStream) -> i32 { AAUDIO_FORMAT_PCM_FLOAT }
pub unsafe fn AAudioStream_getFramesPerBurst(_: *mut AAudioStream) -> i32 { 192 }
pub unsafe fn AAudioStream_getXRunCount(_: *mut AAudioStream) -> i32 { 0 }
pub unsafe fn AAudioStream_getState(_: *mut AAudioStream) -> i32 { 0 }
pub unsafe fn AAudioStream_setBufferSizeInFrames(_: *mut AAudioStream, _: i32) -> i32 { 0 }
pub unsafe fn AAudioStream_requestStart(_: *mut AAudioStream) -> i32 { 0 }
pub unsafe fn AAudioStream_requestStop(_: *mut AAudioStream) -> i32 { 0 }
pub unsafe fn AAudioStream_close(_: *mut AAudioStream) -> i32 { 0 }
