//! The soundness fuzz: random loops, every park replayed by the oracle.
//!
//! `FUZZ_CASES` (default 20000) sets the count of the plain test. The big run is
//! `cargo test --release -p idle-detect --test fuzz -- --ignored`.

mod common;

use common::fuzz::*;

#[test]
fn no_random_loop_makes_an_unsound_park() {
    let t = run_parallel(cases(), 0, None);
    println!("{t:#?}");
    assert!(
        t.parks > t.cases / 200,
        "the generator reaches too few parks: {t:?}"
    );
    assert!(
        t.masked_parks > 0,
        "no park with a masked pending line: {t:?}"
    );
    for (k, name) in ["strict", "transient", "counters", "counters only"]
        .iter()
        .enumerate()
    {
        assert!(
            t.parks_by_rules[k] > 0,
            "the generator reaches no park under the {name} rules: {t:?}"
        );
    }
    assert!(
        t.parks_by_rules[2] > t.parks_by_rules[1],
        "no park needs the counter rule: {t:?}"
    );
    assert_eq!(t.unsound, 0, "{t:?}");
}

#[test]
#[ignore]
fn a_million_random_loops() {
    let n = std::env::var("FUZZ_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000_000);
    let t = run_parallel(n, 1_000_000, None);
    println!("{t:#?}");
    assert_eq!(t.unsound, 0, "{t:?}");
}
