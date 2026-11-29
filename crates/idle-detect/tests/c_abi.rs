//! Builds the static library and `c-test/c_test.c`, then runs it. Needs `cc` on the path.

use std::path::{Path, PathBuf};
use std::process::Command;

fn run(c: &mut Command) -> String {
    let out = c.output().expect("spawn");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{c:?} failed:\n{text}");
    text
}

#[test]
fn the_c_test_passes_against_the_static_library() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("c-abi");
    std::fs::create_dir_all(&tmp).unwrap();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    run(Command::new(cargo)
        .args(["rustc", "--offline", "--lib", "--features", "ffi"])
        .args(["--crate-type", "staticlib", "--manifest-path"])
        .arg(manifest.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&tmp));
    let lib = tmp.join("debug/libidle_detect.a");
    assert!(lib.exists(), "{} missing", lib.display());
    let exe = tmp.join("c_test");
    run(Command::new("cc")
        .args(["-std=gnu11", "-Wall", "-Wextra", "-Werror", "-O1", "-I"])
        .arg(manifest.join("include"))
        .arg("-o")
        .arg(&exe)
        .arg(manifest.join("c-test/c_test.c"))
        .arg(&lib)
        .args(["-lpthread", "-ldl", "-lm"]));
    let out = run(&mut Command::new(&exe));
    assert!(out.contains(" 0 failed"), "{out}");
}
