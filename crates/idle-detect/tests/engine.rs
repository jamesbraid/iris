//! Which interrupts nominate a loop, and how the back-off spaces them out.

mod common;

use common::asm::*;
use common::*;
use idle_detect::{AccessKind, Config, Engine, Outcome, Policy, Reason, Snapshot};
use std::cell::Cell;

fn kernel(pc: u64) -> Snapshot {
    Snapshot { pc, ..snap() }
}

/// A machine that parks, or one that holds every processor.
fn machine(hold: bool) -> Flat {
    let mut f = flat(&idle_loop(3));
    f.hold = hold;
    f
}

#[test]
fn a_kernel_interrupt_nominates_its_pc() {
    let mut e = Engine::new(Config::default());
    assert!(e.nominate(&machine(false), &kernel(0x8000_1000)));
}

#[test]
fn a_state_that_could_not_wait_is_not_nominated() {
    let mut e = Engine::new(Config::default());
    let bad = [
        Snapshot {
            kernel: false,
            ..kernel(0)
        },
        Snapshot {
            ie: false,
            ..kernel(0)
        },
        Snapshot { im: 0, ..kernel(0) },
        Snapshot {
            exl: true,
            ..kernel(0)
        },
        Snapshot {
            erl: true,
            ..kernel(0)
        },
    ];
    for s in bad {
        assert!(!e.nominate(&machine(false), &s), "{s:?}");
    }
    assert!(!e.nominate(&machine(true), &kernel(0)));
}

/// Interrupts skipped between two nominations, after each of `n` misses in a row.
fn gaps(e: &mut Engine, n: usize) -> Vec<u32> {
    (0..n)
        .map(|_| {
            e.breakpoint_not_hit();
            let mut skipped = 0;
            while !e.nominate(&machine(false), &kernel(0)) {
                skipped += 1;
            }
            skipped
        })
        .collect()
}

#[test]
fn consecutive_misses_double_the_back_off_from_2_to_64_interrupts() {
    let mut e = Engine::new(Config::default());
    assert_eq!(gaps(&mut e, 8), [2, 4, 8, 16, 32, 64, 64, 64]);
}

#[test]
fn user_mode_interrupts_do_not_use_up_the_back_off() {
    let mut e = Engine::new(Config::default());
    e.breakpoint_not_hit();
    for _ in 0..10 {
        let user = Snapshot {
            kernel: false,
            ..kernel(0)
        };
        assert!(!e.nominate(&machine(false), &user));
    }
    let skipped = (0..)
        .take_while(|_| !e.nominate(&machine(false), &kernel(0)))
        .count();
    assert_eq!(skipped, 2);
}

#[test]
fn reset_forgets_the_back_off() {
    let mut e = Engine::new(Config::default());
    gaps(&mut e, 3);
    e.reset();
    assert!(e.nominate(&machine(false), &kernel(0)));
    assert_eq!(gaps(&mut e, 1), [2]);
}

#[test]
fn reset_also_ends_a_back_off_in_progress() {
    let mut e = Engine::new(Config::default());
    e.breakpoint_not_hit();
    e.reset();
    assert!(e.nominate(&machine(false), &kernel(0)));
}

#[test]
fn a_back_off_maximum_below_the_minimum_is_raised_to_it() {
    let cfg = Config {
        backoff_min: 8,
        backoff_max: 2,
        ..Config::default()
    };
    let mut e = Engine::new(cfg);
    assert_eq!(gaps(&mut e, 2), [8, 8]);
}

#[test]
fn a_loop_that_proves_parks_on_the_words_it_read() {
    let (mut e, m) = (Engine::new(Config::default()), machine(false));
    assert!(e.nominate(&m, &kernel(anchor())));
    let Outcome::Park(inputs) = e.prove(&m, &regs(), &snap()) else {
        panic!("expected a park");
    };
    assert!(inputs.iter().any(|i| i.word == CODE));
}

#[test]
fn a_refusal_is_retried_at_later_visits_and_then_backs_off() {
    let (mut e, m) = (Engine::new(Config::default()), machine(false));
    let mut dead = regs();
    dead.gpr[A0 as usize] = 0x1234;
    assert!(e.nominate(&m, &kernel(anchor())));
    for _ in 0..8 {
        assert_eq!(e.prove(&m, &dead, &snap()), Outcome::Retry(Reason::Fault));
    }
    assert_eq!(e.prove(&m, &dead, &snap()), Outcome::Stop(Reason::Fault));
    assert!(!e.nominate(&m, &kernel(anchor())));
    assert!(!e.nominate(&m, &kernel(anchor())));
    assert!(e.nominate(&m, &kernel(anchor())));
}

#[test]
fn a_nomination_starts_the_retries_again_and_a_park_resets_the_back_off() {
    let (mut e, m) = (Engine::new(Config::default()), machine(false));
    let mut dead = regs();
    dead.gpr[A0 as usize] = 0x1234;
    for _ in 0..3 {
        while !e.nominate(&m, &kernel(anchor())) {}
        while matches!(e.prove(&m, &dead, &snap()), Outcome::Retry(_)) {}
    }
    // Three refusals in a row: the next gap is 8 interrupts.
    assert_eq!((0..9).filter(|_| !e.nominate(&m, &kernel(0))).count(), 8);
    assert!(matches!(e.prove(&m, &regs(), &snap()), Outcome::Park(_)));
    e.breakpoint_not_hit();
    assert_eq!((0..3).filter(|_| !e.nominate(&m, &kernel(0))).count(), 2);
}

#[test]
fn an_engine_reused_across_proofs_forgets_each_pass() {
    // The proof's scratch is cleared by a counter, so a pass must not see an earlier one.
    let loops = [
        idle_loop(4),
        idle_loop(10),
        idle_loop(2),
        vec![mfc0(T0, 9)],
        idle_loop(4),
    ];
    let mut shared = Engine::new(Config::default());
    for code in loops {
        let m = flat(&code);
        let mut fresh = Engine::new(Config::default());
        let inputs = |e: &mut Engine| match e.prove(&m, &regs(), &snap()) {
            Outcome::Park(i) => Some(i.to_vec()),
            Outcome::Retry(_) | Outcome::Stop(_) => None,
        };
        assert_eq!(inputs(&mut shared), inputs(&mut fresh));
    }
}

#[test]
fn a_proof_runs_on_the_smallest_thread_stack() {
    // 16 KiB is the least a Linux thread gets. The engine is built outside, where it fits.
    let mut e = Box::new(Engine::new(Config::default()));
    let m = flat(&idle_loop(10));
    let parked = std::thread::Builder::new()
        .stack_size(16 * 1024)
        .spawn(move || matches!(e.prove(&m, &regs(), &snap()), Outcome::Park(_)))
        .unwrap()
        .join()
        .unwrap();
    assert!(parked);
}

#[test]
fn a_new_nomination_gets_its_retries_again() {
    let (mut e, m) = (Engine::new(Config::default()), machine(false));
    let mut dead = regs();
    dead.gpr[A0 as usize] = 0x1234;
    assert!(e.nominate(&m, &kernel(anchor())));
    while matches!(e.prove(&m, &dead, &snap()), Outcome::Retry(_)) {}
    while !e.nominate(&m, &kernel(anchor())) {}
    assert_eq!(e.prove(&m, &dead, &snap()), Outcome::Retry(Reason::Fault));
}

/// A machine that counts how often it is asked whether it may park.
struct Counting<'a>(&'a Flat, Cell<u32>);

impl Policy for Counting<'_> {
    fn translate(&self, va: u64, kind: AccessKind) -> Result<u64, Reason> {
        self.0.translate(va, kind)
    }
    fn word(&self, pa: u64) -> Option<u64> {
        self.0.word(pa)
    }
    fn allow_park(&self, s: &Snapshot) -> bool {
        self.1.set(self.1.get() + 1);
        self.0.allow_park(s)
    }
}

#[test]
fn the_machine_is_asked_last_and_only_about_a_state_that_passed_the_rest() {
    let f = machine(false);
    let (user, parkable) = (
        Snapshot {
            kernel: false,
            ..snap()
        },
        snap(),
    );
    for (s, asked) in [(user, 0), (parkable, 1)] {
        let m = Counting(&f, Cell::new(0));
        let mut e = Engine::new(Config::default());
        e.nominate(&m, &s);
        assert_eq!(m.1.get(), asked, "nominate, kernel={}", s.kernel);
        let m = Counting(&f, Cell::new(0));
        e.prove(&m, &regs(), &s);
        assert_eq!(m.1.get(), asked, "prove, kernel={}", s.kernel);
    }
}

#[test]
fn an_engine_is_built_on_a_64_kib_thread() {
    // QEMU's vCPU threads take the default stack, which musl makes 128 KiB, 64 KiB at the least.
    let built = std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(|| {
            let e = Box::new(Engine::new(Config::default()));
            std::hint::black_box(&e);
        })
        .unwrap()
        .join();
    assert!(built.is_ok());
}
