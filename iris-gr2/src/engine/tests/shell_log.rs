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
    // Level 2 takes guest errors only, so the debug line is not written at all.
    assert_eq!(unsafe { iris_engine_log_set(Some(cb), null_mut(), 2) }, IRIS_ENGINE_OK);
    crate::dlog!(crate::devlog::LogModule::Gr2, "shell_log gr2: debug line before level 4");
    iris_base::dlog_guest!(crate::devlog::LogModule::Gr2, "shell_log gr2: guest error {}", 7);
    assert_eq!(unsafe { iris_engine_log_set(Some(cb), null_mut(), 4) }, IRIS_ENGINE_OK);
    crate::dlog!(crate::devlog::LogModule::Gr2, "shell_log gr2: debug line {}", 9);
    // The interpreter's reports of what it does not model are not developer-only: command 1 is one, and a
    // command cut off by the next token is dropped.
    let mut e = crate::hq2_tests::engine();
    crate::hq2_tests::feed(&mut e, &[(1, 0), (crate::hq2::PUC_RECTI2D, 0), (crate::hq2::PUC_DATA, 0), (1, 0)]);
    assert_eq!(unsafe { iris_engine_log_set(None, null_mut(), 0) }, IRIS_ENGINE_OK);
    crate::dlog!(crate::devlog::LogModule::Gr2, "shell_log gr2: debug line after the callback is gone");

    let lines = LINES.lock().unwrap().iter().filter(|(_, l)| l.starts_with("shell_log gr2:")).cloned().collect::<Vec<_>>();
    assert_eq!(lines, [(2, "shell_log gr2: guest error 7".to_string()), (4, "shell_log gr2: debug line 9".to_string())]);
    // Other tests feed the interpreter too, so look for these two lines among whatever level 4 collected.
    let at4: Vec<String> = LINES.lock().unwrap().iter().filter(|(l, _)| *l == 4).map(|(_, t)| t.clone()).collect();
    for want in ["HQ2: unimplemented command 1 (0x1) data 0x00000000", "HQ2: command 405 dropped after 2/4 words"] {
        assert!(at4.iter().any(|t| t == want), "{want:?} not in {at4:?}");
    }
}
