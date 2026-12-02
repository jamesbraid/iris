//! Weaken the refusals one at a time and see whether the tests notice: the case table
//! (`wrong_answers`) or the fuzz against the oracle must fail for each. Run:
//! `cargo test --release -p idle-detect --features mutate --test mutation -- --nocapture`

mod common;

use common::fuzz::run_parallel;
use common::wrong_answers;
use idle_detect::test_hooks::{self as mutate, Mutant};
use idle_detect::Reason::*;

const CASES: u64 = 20_000;

fn mutants() -> Vec<Mutant> {
    let reasons = [
        UserMode,
        IeOff,
        MaskZero,
        Pending,
        ExceptionLevel,
        DelaySlot,
        Watch,
        Denied,
        K0K1,
        Cp0Read,
        Cp0Write,
        Tlb,
        Eret,
        Wait,
        Trap,
        ExceptionArithmetic,
        Fp,
        Unaligned,
        LoadLinked,
        StoreConditional,
        CacheInstruction,
        UnknownInsn,
        StoreToCode,
        CounterFlow,
        StatusMismatch,
    ];
    let mut v: Vec<_> = reasons.into_iter().map(Mutant::Allow).collect();
    v.extend([
        Mutant::SkipRegsCheck,
        Mutant::SkipHiLoCheck,
        Mutant::SkipCleanCheck,
        Mutant::SkipStackWindow,
        Mutant::SkipStatusCheck,
        Mutant::SkipStoreInputs,
    ]);
    v
}

#[test]
fn every_weakened_refusal_is_noticed() {
    mutate::set(None);
    assert_eq!(
        wrong_answers(),
        Vec::<String>::new(),
        "the unmutated cases must pass"
    );
    let clean = run_parallel(CASES, 0, None);
    assert_eq!(clean.unsound, 0, "{clean:?}");
    let mut missed = vec![];
    for m in mutants() {
        mutate::set(Some(m));
        let cases = wrong_answers();
        mutate::set(None);
        let fuzz = run_parallel(CASES, 0, Some(m));
        println!(
            "{m:<28?} cases {:>2} fuzz {:>5} unsound",
            cases.len(),
            fuzz.unsound
        );
        if cases.is_empty() && fuzz.unsound == 0 {
            missed.push(m);
        }
    }
    assert!(missed.is_empty(), "undetected: {missed:?}");
}
