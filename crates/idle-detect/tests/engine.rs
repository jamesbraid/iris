//! Which interrupts nominate a loop, and how the back-off spaces them out.

use idle_detect::{Config, Engine, Policy, Snapshot};

struct Hold(bool);

impl Policy for Hold {
    fn allow_park(&self, _: &Snapshot) -> bool {
        !self.0
    }
}

fn kernel(pc: u64) -> Snapshot {
    Snapshot {
        pc,
        kernel: true,
        ie: true,
        im: 0x80,
        ..Snapshot::default()
    }
}

#[test]
fn a_kernel_interrupt_nominates_its_pc() {
    let mut e = Engine::new(Config::default());
    assert!(e.nominate(&Hold(false), &kernel(0x8000_1000)));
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
        assert!(!e.nominate(&Hold(false), &s), "{s:?}");
    }
    assert!(!e.nominate(&Hold(true), &kernel(0)));
}

/// Interrupts skipped between two nominations, after each of `n` misses in a row.
fn gaps(e: &mut Engine, n: usize) -> Vec<u32> {
    (0..n)
        .map(|_| {
            e.breakpoint_not_hit();
            let mut skipped = 0;
            while !e.nominate(&Hold(false), &kernel(0)) {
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
        assert!(!e.nominate(&Hold(false), &user));
    }
    let skipped = (0..)
        .take_while(|_| !e.nominate(&Hold(false), &kernel(0)))
        .count();
    assert_eq!(skipped, 2);
}

#[test]
fn reset_forgets_the_back_off() {
    let mut e = Engine::new(Config::default());
    gaps(&mut e, 3);
    e.reset();
    assert!(e.nominate(&Hold(false), &kernel(0)));
    assert_eq!(gaps(&mut e, 1), [2]);
}

#[test]
fn reset_also_ends_a_back_off_in_progress() {
    let mut e = Engine::new(Config::default());
    e.breakpoint_not_hit();
    e.reset();
    assert!(e.nominate(&Hold(false), &kernel(0)));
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
