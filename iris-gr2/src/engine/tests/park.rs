//! How the HQ2 thread waits for work: parked until a push signals it, dozing without a signal, and
//! woken by a stop or a waiting caller. The counters say which wait it is in; timing is only a bound.

use crate::engine::support;

use sgi_engine::{BoardEngine, Write};
use crate::hq2;
use crate::Gr2;
use crate::variant::Gr2Variant;
use std::time::{Duration, Instant};
use crate::engine::support::*;

/// A parked thread that is never signalled still wakes by itself after 50 ms.
const BACKSTOP_BOUND: Duration = Duration::from_millis(25);

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::yield_now();
    }
}

fn push(rig: &mut Rig, n: u32) {
    for i in 0..n {
        assert_eq!(rig.e.try_store(0x40000 + 4 * hq2::PUC_COLOR, 32, i as u64), Write::Done);
    }
}

fn parks(g: &Gr2) -> u64 {
    g.hq_wait_counts().1
}

#[test]
fn a_parked_hq2_wakes_for_a_push_and_drains_it() {
    let mut rig = Rig::new(Gr2Variant::Xz);
    for round in 0..3 {
        let before = parks(rig.e.board());
        until("the HQ2 to park", || parks(rig.e.board()) > before);
        let at = rig.e.board().progress_position();
        push(&mut rig, 100);
        until("the pushed words to drain", || rig.e.board().idle());
        assert_ne!(rig.e.board().progress_position(), at, "round {round}: the HQ2 consumed them");
    }
}

#[test]
fn a_push_made_as_the_hq2_parks_is_not_lost() {
    const ROUNDS: usize = 200;
    let mut rig = Rig::new(Gr2Variant::Xz);
    let mut slow = 0;
    for _ in 0..ROUNDS {
        let before = parks(rig.e.board());
        until("the HQ2 to park", || parks(rig.e.board()) > before);
        // The count rises just before the thread parks: this push lands in that window.
        push(&mut rig, 1);
        let t0 = Instant::now();
        until("the push to drain", || rig.e.board().idle());
        slow += (t0.elapsed() > BACKSTOP_BOUND) as usize;
    }
    assert!(slow < ROUNDS / 4, "{slow} of {ROUNDS} pushes waited out the backstop");
}

#[test]
fn stopping_wakes_a_parked_hq2() {
    let mut fastest = Duration::MAX;
    for _ in 0..5 {
        let mut rig = Rig::new(Gr2Variant::Xz);
        until("the HQ2 to park", || parks(rig.e.board()) > 0);
        let t0 = Instant::now();
        rig.e.quiesce(u64::MAX).unwrap();
        fastest = fastest.min(t0.elapsed());
    }
    assert!(fastest < BACKSTOP_BOUND, "a stop took {fastest:?}, the HQ2 slept through it");
}

#[test]
fn dropping_wakes_a_parked_hq2() {
    let mut fastest = Duration::MAX;
    for _ in 0..5 {
        let rig = Rig::new(Gr2Variant::Xz);
        until("the HQ2 to park", || parks(rig.e.board()) > 0);
        let t0 = Instant::now();
        drop(rig);
        fastest = fastest.min(t0.elapsed());
    }
    assert!(fastest < BACKSTOP_BOUND, "a drop took {fastest:?}, the HQ2 slept through it");
}

fn dozes(g: &Gr2) -> u64 {
    g.hq_wait_counts().0
}

/// Dozing restarts with every word, not once per run: a mutant that never resets stops after the first four.
#[test]
fn an_hq2_dozes_again_after_each_word() {
    let mut rig = Rig::new(Gr2Variant::Xz);
    for round in 0..5 {
        let before = parks(rig.e.board());
        until("the HQ2 to park", || parks(rig.e.board()) > before);
        let at = dozes(rig.e.board());
        push(&mut rig, 1);
        until(&format!("round {round}: the HQ2 to doze after its word"), || dozes(rig.e.board()) > at);
    }
}

/// A word pushed during a doze is taken at its end, 50 us, not at a long timer's.
#[test]
fn a_word_pushed_during_a_doze_drains_when_it_ends() {
    const ROUNDS: usize = 20;
    let mut rig = Rig::new(Gr2Variant::Xz);
    let mut slow = 0;
    for _ in 0..ROUNDS {
        let at = dozes(rig.e.board());
        push(&mut rig, 1);
        until("the HQ2 to doze", || dozes(rig.e.board()) > at);
        push(&mut rig, 1);
        let t0 = Instant::now();
        until("the push to drain", || rig.e.board().idle());
        slow += (t0.elapsed() > BACKSTOP_BOUND) as usize;
    }
    assert!(slow < ROUNDS / 4, "{slow} of {ROUNDS} words waited out a long doze");
}

/// Each way a caller waits for the HQ2 ends its doze at once: the kick counter rises for it, again and again.
#[test]
fn a_waiting_caller_cuts_a_doze_short() {
    const KICKS: u64 = 3;
    let waits = ["wait_idle", "a busy read", "a FIN3 poll", "the version register", "HQ_GEPC", "a short pull", "the board's wait_idle"];
    let mut rig = Rig::new(Gr2Variant::Xz);
    let kicks = |rig: &Rig| rig.e.board().hq_wait_counts().2;
    for (wait, name) in waits.iter().enumerate() {
        let was = kicks(&rig);
        for _ in 0..5000 {
            // One word starts a cycle (a parked HQ2 is woken for it): it ends in a doze.
            let at = dozes(rig.e.board());
            push(&mut rig, 1);
            until("the HQ2 to doze", || dozes(rig.e.board()) > at);
            match wait {
                0 => {
                    push(&mut rig, 1);
                    rig.e.wait_idle(rig.now, 1_000_000);
                }
                1 => {
                    // The read port: nothing to read yet, and the HQ2 has work.
                    push(&mut rig, 1);
                    let _ = rig.e.read(0x6a068, 32);
                }
                2 => {
                    assert_eq!(rig.e.try_store(0x40000 + 4 * hq2::HQ_GL_FIN3, 32, 0), Write::Done);
                    let _ = rig.e.read(0x6b000, 32);
                }
                5 => {
                    push(&mut rig, 1);
                    let _ = rig.e.pull_words(0x6a068, &mut [0; 4]);
                }
                6 => {
                    push(&mut rig, 1);
                    rig.e.board().wait_idle();
                }
                _ => {
                    // What Xsgi and GL poll for a Finish, and the other registers that report the HQ2's output.
                    push(&mut rig, 1);
                    let reg = if wait == 3 { hq2::HQ_VERSION } else { hq2::HQ_GEPC };
                    let _ = rig.e.read(0x6a000 + reg, 32);
                }
            }
            if kicks(&rig) >= was + KICKS {
                break;
            }
            until("the HQ2 to drain", || rig.e.board().idle());
        }
        assert!(kicks(&rig) >= was + KICKS, "{name}: only {} kicks reached a dozing HQ2", kicks(&rig) - was);
    }
}
