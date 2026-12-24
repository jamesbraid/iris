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

#[test]
fn a_dlog_line_reaches_the_shells_callback() {
    // Level 2 takes guest errors only, so the debug line is not formatted at all.
    assert_eq!(unsafe { iris_engine_log_set(Some(cb), null_mut(), 2) }, IRIS_ENGINE_OK);
    crate::dlog!(crate::devlog::LogModule::Odyssey, "shell_log odyssey: debug line before level 4");
    iris_base::dlog_guest!(crate::devlog::LogModule::Odyssey, "shell_log odyssey: guest error {}", 7);
    assert_eq!(unsafe { iris_engine_log_set(Some(cb), null_mut(), 4) }, IRIS_ENGINE_OK);
    crate::dlog!(crate::devlog::LogModule::Odyssey, "shell_log odyssey: debug line {}", 9);
    assert_eq!(unsafe { iris_engine_log_set(None, null_mut(), 0) }, IRIS_ENGINE_OK);
    crate::dlog!(crate::devlog::LogModule::Odyssey, "shell_log odyssey: debug line after the callback is gone");

    let lines = LINES.lock().unwrap().iter().filter(|(_, l)| l.starts_with("shell_log odyssey:")).cloned().collect::<Vec<_>>();
    assert_eq!(lines, [(2, "shell_log odyssey: guest error 7".to_string()), (4, "shell_log odyssey: debug line 9".to_string())]);
}
