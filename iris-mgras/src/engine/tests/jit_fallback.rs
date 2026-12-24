//! A shader that fails to compile leaves the interpreter drawing, the same
//! words, with one log line for the failures rather than the compiler's dump.
#![cfg(feature = "gr4-jit")]

use crate::engine::support;

use std::sync::atomic::{AtomicU32, Ordering};

use crate::engine::engine::Mode;
use crate::rss_jit::{MODE_OFF, MODE_SYNC};
use crate::engine::support::*;

static WARNS: AtomicU32 = AtomicU32::new(0);
static DEBUGS: AtomicU32 = AtomicU32::new(0);

struct Counter;

impl log::Log for Counter {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        if r.args().to_string().starts_with("GR4 JIT") {
            match r.level() {
                log::Level::Warn => WARNS.fetch_add(1, Ordering::SeqCst),
                _ => DEBUGS.fetch_add(1, Ordering::SeqCst),
            };
        }
    }
    fn flush(&self) {}
}

#[test]
fn a_failed_compile_falls_back_to_the_interpreter() {
    // The variable fails every compile in the process, so the body runs in a child that has it.
    if std::env::var_os("GR4_JIT_INJECT_FAIL").is_none() {
        let name = "engine::tests::jit_fallback::a_failed_compile_falls_back_to_the_interpreter";
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env("GR4_JIT_INJECT_FAIL", "1")
            .output()
            .unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && stdout.contains("1 passed"), "child {}:\n{stdout}{stderr}", out.status);
        return;
    }
    log::set_logger(&Counter).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    let rep = parse(REPLAYS.iter().find(|r| r.0 == "gl-swap-tmesh-sphere").unwrap().1);
    let interpreter = play(&rep, Mode::Inline, Some(MODE_OFF), Drive::Each);

    let mut p = Player::new(config(&rep.head, Mode::Inline, Some(MODE_SYNC)), Drive::Each);
    rep.cmds.iter().for_each(|c| p.apply(c));
    let jit = p.finish();
    let (hits, misses, _) = p.e.jit_counts();

    assert_eq!(jit.hash, interpreter.hash, "the interpreter drew different words");
    assert_eq!(hits, 0, "a shader ran that should have failed to compile");
    assert!(misses > 0, "no primitive asked for a shader");
    assert_eq!(WARNS.load(Ordering::SeqCst), 1, "one warning for all the failures");
    assert!(DEBUGS.load(Ordering::SeqCst) > 0, "the others are at debug");
}
