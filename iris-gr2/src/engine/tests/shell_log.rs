//! The board's `dlog!` lines reach the shell's log callback, the way its `log` lines do.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::null_mut;
use std::sync::Mutex;

use sgi_engine::ffi::{iris_engine_log_set, IRIS_ENGINE_OK};

static LINES: Mutex<Vec<(c_int, String)>> = Mutex::new(Vec::new());

unsafe extern "C" fn cb(_: *mut c_void, level: c_int, text: *const c_char) {
    let line = unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned();
    LINES.lock().unwrap().push((level, line));
}

/// What `dlog!` expands to: a `dev` module may have no plain `dlog!` site, tests included.
fn debug_line(args: std::fmt::Arguments) {
    if crate::devlog::devlog_is_active(crate::devlog::LogModule::Gr2) {
        crate::devlog::DEVLOG.write(crate::devlog::LogModule::Gr2, args);
    }
}

#[test]
fn a_dlog_line_reaches_the_shells_callback() {
    // Level 2 takes guest errors only, so the debug line is not written at all.
    assert_eq!(unsafe { iris_engine_log_set(Some(cb), null_mut(), 2) }, IRIS_ENGINE_OK);
    debug_line(format_args!("shell_log gr2: debug line before level 4"));
    iris_base::dlog_guest!(crate::devlog::LogModule::Gr2, "shell_log gr2: guest error {}", 7);
    assert_eq!(unsafe { iris_engine_log_set(Some(cb), null_mut(), 4) }, IRIS_ENGINE_OK);
    debug_line(format_args!("shell_log gr2: debug line {}", 9));
    assert_eq!(unsafe { iris_engine_log_set(None, null_mut(), 0) }, IRIS_ENGINE_OK);
    debug_line(format_args!("shell_log gr2: debug line after the callback is gone"));

    let lines = LINES.lock().unwrap().iter().filter(|(_, l)| l.starts_with("shell_log gr2:")).cloned().collect::<Vec<_>>();
    assert_eq!(lines, [(2, "shell_log gr2: guest error 7".to_string()), (4, "shell_log gr2: debug line 9".to_string())]);
}
