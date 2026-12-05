//! The binary's exit codes and fault report, which the unit tests cannot reach.

use std::process::{Command, Output};

fn bench(args: &[&str], fault: Option<&str>) -> (Output, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_gfx-bench"));
    c.args(args).env_remove("GFX_BENCH_FAULT");
    if let Some(engine) = fault {
        c.env("GFX_BENCH_FAULT", engine);
    }
    let o = c.output().expect("run gfx-bench");
    let (out, err) = (String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned());
    (o, out, err)
}

#[test]
fn a_faulting_engine_exits_2_and_the_others_still_report() {
    let (o, out, err) = bench(&["--engine", "kona", "--engine", "gr2", "--paths", "cpu", "--quick"], Some("kona"));
    assert_eq!(o.status.code(), Some(2), "{err}");
    assert!(err.contains("FAULT kona: injected fault"), "{err}");
    assert!(out.lines().any(|l| l.starts_with("gr2 ") && l.contains("x desktop redraw")), "{out}");
}

#[test]
fn bad_arguments_exit_2() {
    for args in [&["--paths", "bogus"][..], &["--frobnicate"], &["--engine", "gl"]] {
        let (o, _, err) = bench(args, None);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains("gfx-bench:"), "{err}");
    }
}

#[test]
fn an_asked_path_with_no_row_is_a_fault_without_require() {
    let (o, out, err) = bench(&["--engine", "gr2", "--paths", "gpu"], None);
    assert_eq!(o.status.code(), Some(2), "{err}");
    assert!(err.contains("FAULT paths: no gpu row was measured"), "{err}");
    assert!(!out.contains("cpu"), "a GPU-only run printed a cpu row: {out}");
}

#[test]
fn json_stdout_holds_only_rows() {
    let (o, out, err) = bench(&["--engine", "gr2", "--paths", "cpu", "--quick", "--json"], None);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(!out.is_empty() && out.lines().all(|l| l.starts_with('{') && l.ends_with('}')), "{out}");
}
