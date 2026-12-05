//! Loops shaped like a stock kernel's idle pass: Status toggled to mask interrupts, a lock
//! taken and released with LL/SC, counters that grow each pass. What each rule accepts, what
//! it refuses and why.

mod common;

use common::asm::*;
use common::sim::Machine;
use common::trace;
use common::*;
use idle_detect::{Config, Engine, Outcome, Policy, Reason, Regs, Snapshot};

const LOCK: u64 = FLAGS + 0x100;
const CTR: u64 = FLAGS + 0x200;
const CTR2: u64 = FLAGS + 0x300;
const AT: u32 = 1;

fn all() -> Config {
    Config {
        transient_stores: true,
        counters: true,
        ..cfg()
    }
}

fn r() -> Regs {
    let mut r = regs();
    r.gpr[A1 as usize] = KSEG0 + LOCK;
    r.gpr[A2 as usize] = KSEG0 + CTR;
    r.gpr[A3 as usize] = KSEG0 + CTR2;
    r
}

/// Interrupts off: Status read, the low five bits cleared, written back.
/// An instruction of the REGIMM group: `rt` selects it.
fn regimm(rt: u32, rs: u32, imm: i32) -> u32 {
    (1 << 26) | (rs << 21) | (rt << 16) | (imm as u32 & 0xffff)
}

fn irq_off(t: u32) -> Vec<u32> {
    vec![mfc0(t, 12), ori(t, t, 0x1f), xori(t, t, 0x1f), mtc0(t, 12)]
}

/// Interrupts on: IE set, EXL, ERL and KSU cleared, the rest as read.
fn irq_on(t: u32) -> Vec<u32> {
    vec![mfc0(t, 12), ori(t, t, 0x1f), xori(t, t, 0x1e), mtc0(t, 12)]
}

/// ll t2,0(base); bne t2,zero,spin; sc t1,0(base); beql t1,zero,retry
fn lock(base: u32) -> Vec<u32> {
    vec![
        addiu(T1, ZERO, 1),
        ll(T2, base, 0),
        bne(T2, ZERO, -2),
        or(AT, T1, ZERO),
        sc(AT, base, 0),
        beql(AT, ZERO, -5),
        nop(),
    ]
}

fn unlock(base: u32) -> Vec<u32> {
    vec![sync(), sb(ZERO, base, 3)]
}

/// ll t2,0(base); addiu t1,t2,8; sc t1,0(base); beql t1,zero,retry. Afterwards t2 holds the
/// counter's old value and t1 the sc's success.
fn bump(base: u32) -> Vec<u32> {
    vec![
        ll(T2, base, 0),
        addiu(T1, T2, 8),
        sc(T1, base, 0),
        beql(T1, ZERO, -4),
        nop(),
    ]
}

/// The pass: `parts` in order, then the poll that ends the loop when a0's flag is set. The
/// loop leaves its branch and slot to the last two words.
fn looped(parts: &[Vec<u32>]) -> Vec<u32> {
    let mut c: Vec<u32> = parts.concat();
    c.push(lw(T3, A0, 0));
    let back = -(c.len() as i32) - 1;
    c.extend([beq(T3, ZERO, back), nop(), brk()]);
    c
}

fn stock() -> Vec<u32> {
    looped(&[irq_off(T0), lock(A1), bump(A2), unlock(A1), irq_on(T0)])
}

/// Memory for `code` with the counter at `CTR` holding `v` (a 4-byte word at its start).
fn with_counter(code: &[u32], v: u64) -> Flat {
    let mut f = flat(code);
    f.put(CTR, v, 4);
    f
}

fn go(code: &[u32], cfg: &Config) -> Result<Park, Reason> {
    prove_with(&flat(code), cfg, &r(), &snap())
}

fn go_with(f: &Flat, cfg: &Config) -> Result<Park, Reason> {
    prove_with(f, cfg, &r(), &snap())
}

/// Like `go_with`, with HI and LO as the anchor has them.
fn go_hilo(f: &Flat, cfg: &Config, hi: u64, lo: u64) -> Result<Park, Reason> {
    let mut regs = r();
    (regs.hi, regs.lo) = (hi, lo);
    prove_with(f, cfg, &regs, &snap())
}

fn why(code: &[u32], cfg: &Config) -> Reason {
    go(code, cfg).expect_err("expected a refusal")
}

fn plain() -> Config {
    cfg()
}

fn transient() -> Config {
    Config {
        transient_stores: true,
        ..cfg()
    }
}

fn counters_only() -> Config {
    Config {
        counters: true,
        ..cfg()
    }
}

#[test]
fn the_status_toggle_alone_parks_with_the_default_rules() {
    let c = looped(&[irq_off(T0), irq_on(T0)]);
    assert!(go(&c, &plain()).is_ok());
}

#[test]
fn a_lock_taken_and_released_needs_transient_stores() {
    let c = looped(&[irq_off(T0), lock(A1), unlock(A1), irq_on(T0)]);
    assert_eq!(why(&c, &plain()), Reason::NotIdempotent);
    let p = go(&c, &transient()).unwrap();
    assert!(p.inputs().iter().any(|i| i.word == LOCK && i.mask != 0));
}

#[test]
fn counters_need_the_counters_rule() {
    let c = looped(&[bump(A2)]);
    assert_eq!(why(&c, &plain()), Reason::NotIdempotent);
    assert_eq!(why(&c, &transient()), Reason::NotIdempotent);
    let p = go(&c, &counters_only()).unwrap();
    assert!(p.inputs().iter().any(|i| i.word == CTR && i.mask == 0x0f));
}

#[test]
fn a_park_counts_the_counters_it_leaves_frozen() {
    // The machine bounds a park that freezes a counter, so the count must be exact.
    assert_eq!(go(&stock(), &all()).unwrap().1, 1);
    let two = looped(&[bump(A2), bump(A3)]);
    assert_eq!(go(&two, &counters_only()).unwrap().1, 2);
    // A lock put back and a Status toggle freeze nothing.
    let lock_only = looped(&[irq_off(T0), lock(A1), unlock(A1), irq_on(T0)]);
    assert_eq!(go(&lock_only, &all()).unwrap().1, 0);
    assert_eq!(
        go(&looped(&[irq_off(T0), irq_on(T0)]), &plain()).unwrap().1,
        0
    );
}

#[test]
fn a_refusal_after_a_counter_park_reports_no_counters() {
    let f = flat(&stock());
    let mut e = Engine::new(all());
    assert!(matches!(e.prove(&f, &r(), &snap()), Outcome::Park(_)));
    assert_eq!(e.park_counters(), 1);
    let mut moved = r();
    moved.gpr[A2 as usize] = 0;
    assert!(!matches!(e.prove(&f, &moved, &snap()), Outcome::Park(_)));
    assert_eq!(e.park_counters(), 0);
}

#[test]
fn a_nomination_or_a_reset_ends_the_count_of_the_last_park() {
    let f = flat(&stock());
    let mut e = Engine::new(all());
    assert!(matches!(e.prove(&f, &r(), &snap()), Outcome::Park(_)));
    e.nominate(&f, &snap());
    assert_eq!(e.park_counters(), 0);
    assert!(matches!(e.prove(&f, &r(), &snap()), Outcome::Park(_)));
    assert_eq!(e.park_counters(), 1);
    e.reset();
    assert_eq!(e.park_counters(), 0);
}

#[test]
fn counters_alone_do_not_allow_a_lock_taken_and_released() {
    // The counters rule is for words the pass leaves changed, not for one it puts back.
    let c = looped(&[irq_off(T0), lock(A1), unlock(A1), irq_on(T0)]);
    assert_eq!(why(&c, &counters_only()), Reason::NotIdempotent);
}

#[test]
fn the_stock_shaped_pass_parks_with_both_rules() {
    let p = go(&stock(), &all()).unwrap();
    let words: Vec<u64> = p.inputs().iter().map(|i| i.word).collect();
    for w in [LOCK, CTR, FLAGS] {
        assert!(words.contains(&w), "{w:#x} is not an input");
    }
    // Nothing moved while parked, so the park is not stale.
    assert!(!p.stale(|w| flat(&stock()).word(w).unwrap()));
}

#[test]
fn a_changed_lock_or_counter_wakes_the_park() {
    let f = flat(&stock());
    let p = prove_with(&f, &all(), &r(), &snap()).unwrap();
    for pa in [LOCK + 3, CTR + 3] {
        let mut g = flat(&stock());
        g.put(pa, 1, 1);
        assert!(p.stale(|w| g.word(w).unwrap()), "{pa:#x}");
    }
}

#[test]
fn two_counters_and_a_counter_fed_from_another_park() {
    let c = looped(&[
        bump(A2),
        // t0 = counter 1 + 3, stored to counter 2: a counter feeding a counter.
        vec![ll(T0, A2, 0), addiu(T0, T0, 3), sc(T0, A3, 0)]
            .into_iter()
            .chain([beql(T0, ZERO, -4), nop()])
            .collect(),
    ]);
    // The second sequence's sc has no ll of its own address: refused as a store-conditional.
    assert_eq!(why(&c, &all()), Reason::StoreConditional);
    // Counter 2 is stored a counter-derived value by a plain store, and also changes: fine.
    let ok = looped(&[
        bump(A2),
        vec![
            lw(T0, A3, 0),
            lw(T1, A2, 0),
            addu(T0, T0, T1),
            sw(T0, A3, 0),
        ],
    ]);
    assert!(go(&ok, &all()).is_ok());
}

#[test]
fn a_branch_on_a_counter_refuses() {
    // The pass stays the same only while the counter stays positive: it depends on it.
    let likely =
        |op, rs, rt, off| ((op as u32) << 26) | (rs << 21) | (rt << 16) | (off as u32 & 0xffff);
    let brs = [
        beq(T2, ZERO, 1),
        bne(T2, ZERO, 1),
        bgtz(T2, 1),
        blez(T2, 1),
        bltz(T2, 1),
        bgez(T2, 1),
        beql(T2, ZERO, 1),
        likely(21, T2, ZERO, 1),
        likely(22, T2, ZERO, 1),
        likely(23, T2, ZERO, 1),
        regimm(2, T2, 1),
        regimm(3, T2, 1),
        regimm(16, T2, 1),
        regimm(17, T2, 1),
        regimm(18, T2, 1),
        regimm(19, T2, 1),
    ];
    for br in brs {
        let c = looped(&[bump(A2), vec![br, nop()]]);
        assert_eq!(why(&c, &all()), Reason::CounterFlow, "{br:#010x}");
    }
}

#[test]
fn a_counter_that_reaches_a_link_or_a_call_refuses() {
    let ll_ = looped(&[bump(A2), vec![ll(T0, T2, 0), sc(T0, T2, 0)]]);
    let sc_ = looped(&[bump(A2), vec![ll(T0, A1, 0), sc(T0, T2, 0)]]);
    let call = looped(&[bump(A2), vec![jalr(RA, T2), nop()]]);
    let poll = (KSEG0 + CODE) as u32 + 4 * (bump(A2).len() as u32 + 2);
    // The counter holds the lock's address: the link and the call both go somewhere valid.
    for (c, v) in [(ll_, 0x8000_4100), (sc_, 0x8000_4100), (call, poll as u64)] {
        let f = with_counter(&c, v);
        let got = go_with(&f, &all()).err();
        assert_eq!(got, Some(Reason::CounterFlow));
    }
}

#[test]
fn an_address_made_from_a_counter_refuses_even_when_it_lands_on_a_counter() {
    // Counter 2 holds the address of counter 1, and the pass stores to what counter 2 names:
    // another value of counter 2 would store to another word.
    let mut regs = r();
    regs.gpr[S0 as usize] = KSEG0 + CTR;
    let store = looped(&[bump(A3), vec![sw(T2, T2, 0)]]);
    // ll and sc: one of them with the tainted address, the other with a clean copy of it.
    let tainted_ll = looped(&[
        bump(A3),
        vec![ll(T0, T2, 0), addiu(T0, T0, 8), sc(T0, S0, 0)],
    ]);
    let tainted_sc = looped(&[
        bump(A3),
        vec![ll(T0, S0, 0), addiu(T0, T0, 8), sc(T0, T2, 0)],
    ]);
    for c in [store, tainted_ll, tainted_sc] {
        let mut f = flat(&c);
        f.put(CTR2, 0x8000_4200, 4);
        f.put(CTR, 5, 4);
        let got = prove_with(&f, &all(), &regs, &snap()).err();
        assert_eq!(got, Some(Reason::CounterFlow), "{c:x?}");
    }
}

#[test]
fn a_counter_that_reaches_an_address_refuses() {
    // The counter holds an address that is valid and harmless to load, store zero to, or
    // jump to (the poll), so only its being a counter refuses.
    let load = looped(&[bump(A2), vec![lw(T0, T2, 0)]]);
    let store = looped(&[bump(A2), vec![sw(ZERO, T2, 0)]]);
    let jump = looped(&[bump(A2), vec![jr(T2), nop()]]);
    let poll = (KSEG0 + CODE) as u32 + 4 * (bump(A2).len() as u32 + 2);
    for (c, v) in [
        (load, 0x8000_4400),
        (store, 0x8000_4400),
        (jump, poll as u64),
    ] {
        let f = with_counter(&c, v);
        assert_eq!(go_with(&f, &all()).err(), Some(Reason::CounterFlow));
    }
}

#[test]
fn a_counter_stored_anywhere_but_a_counter_refuses() {
    // Stored to a flag the poll reads: the next pass would see another value.
    let to_flag = looped(&[bump(A2), vec![sw(T2, A0, 8)]]);
    assert_eq!(why(&to_flag, &all()), Reason::CounterFlow);
    // Even to the stack, where a restored store is otherwise fine.
    let to_stack = looped(&[bump(A2), vec![sw(T2, SP, 8)]]);
    assert_eq!(why(&to_stack, &all()), Reason::CounterFlow);
    // A counter-derived value copied through registers is still derived.
    let copied = looped(&[
        bump(A2),
        vec![or(T0, T2, ZERO), sll(T1, T0, 1), sw(T1, A0, 8)],
    ]);
    assert_eq!(why(&copied, &all()), Reason::CounterFlow);
}

#[test]
fn a_scrubbed_register_is_no_longer_a_counter() {
    // t2 is overwritten before the store: the flag gets a constant, which is its own value.
    let mut f = flat(&looped(&[
        bump(A2),
        vec![addu(T2, ZERO, ZERO), sw(T2, A0, 8)],
    ]));
    f.put(FLAGS + 8, 0, 4);
    assert!(prove_with(&f, &all(), &r(), &snap()).is_ok());
}

#[test]
fn an_instruction_that_traps_or_selects_on_a_counter_refuses() {
    // The counter starts at 7: a pass that divides by it or overflows on it is not refused
    // for that, only for taking a counter's value.
    let t = |b: Vec<u32>| looped(&[bump(A2), b]);
    // The special-function codes that trap or choose on their operands, with a value of t1
    // that does not make them trap now, and the same codes with the counter second.
    let special = |f: u32, tainted_first: bool, other: u64| {
        let ins = if tainted_first {
            common::asm::r(T2, T0, T3, 0, f)
        } else {
            common::asm::r(T0, T2, T3, 0, f)
        };
        (looped(&[bump(A2), vec![ins]]), other)
    };
    for f in [
        10u32, 11, 26, 27, 30, 31, 32, 34, 44, 46, 48, 49, 50, 51, 52, 54,
    ] {
        for first in [true, false] {
            let mut seen = false;
            for other in [0u64, 7, 100] {
                let (c, other) = special(f, first, other);
                let f2 = with_counter(&c, 7);
                let mut regs = r();
                regs.gpr[T0 as usize] = other;
                match prove_with(&f2, &all(), &regs, &snap()).err() {
                    Some(Reason::CounterFlow) => seen = true,
                    // A trap or a divide by zero for this value: try another.
                    Some(Reason::Trap | Reason::ExceptionArithmetic) => continue,
                    // movz and movn leave the register as it was when they do not move.
                    e => panic!("funct {f} first {first} other {other}: {e:?}"),
                }
                break;
            }
            assert!(seen, "funct {f} first {first}: no value avoids the trap");
        }
    }
    for body in [
        vec![addu(T0, T2, T2), div(T0, T2)],
        vec![divu(T3, T2)],
        vec![movz(T0, T1, T2)],
        vec![movn(T0, T1, T2)],
        vec![movz(T0, T2, T1)],
        vec![add(T0, T2, T1)],
        vec![addi(T0, T2, 1)],
        vec![daddi(T0, T2, 1)],
        vec![teq(T2, ZERO)],
        vec![dsub(T0, T2, T1)],
        // tgei, tgeiu, tlti, tltiu, teqi, tnei against an immediate that does not trap
        vec![regimm(8, T2, 100)],
        vec![regimm(9, T2, 100)],
        vec![regimm(10, T2, 0)],
        vec![regimm(11, T2, 0)],
        vec![regimm(12, T2, 0)],
        vec![regimm(14, T2, 7)],
    ] {
        let f = with_counter(&t(body.clone()), 7);
        assert_eq!(
            go_with(&f, &all()).err(),
            Some(Reason::CounterFlow),
            "{body:x?}"
        );
    }
}

#[test]
fn a_counter_that_gets_through_hi_or_lo_is_followed() {
    // It comes back out of HI/LO into a store to a flag: refused, whichever way in and out.
    let ins = [mult(T2, T2), multu(T2, T2), dmult(T2, T2), dmultu(T2, T2)];
    // The counter is 5: the products are 25 in LO and 0 in HI, which the anchor already has.
    for (k, into) in ins.into_iter().enumerate() {
        for out in [mflo(T0), mfhi(T0)] {
            let c = looped(&[bump(A2), vec![into, out, sw(T0, A0, 8)]]);
            let f = with_counter(&c, 5);
            let got = go_hilo(&f, &all(), 0, 25).err();
            assert_eq!(got, Some(Reason::CounterFlow), "{k} {out:#x}");
        }
    }
    for (into, out, hi, lo) in [(mtlo(T2), mflo(T0), 0, 5), (mthi(T2), mfhi(T0), 5, 0)] {
        let c = looped(&[bump(A2), vec![into, out, sw(T0, A0, 8)]]);
        let f = with_counter(&c, 5);
        assert_eq!(go_hilo(&f, &all(), hi, lo).err(), Some(Reason::CounterFlow));
    }
    // A product of constants is a constant, and may be stored.
    let k = looped(&[vec![
        addiu(T0, ZERO, 3),
        mult(T0, T0),
        mflo(T1),
        sw(T1, A0, 8),
    ]]);
    let mut f = flat(&k);
    f.put(FLAGS + 8, 9, 4);
    assert!(go_hilo(&f, &all(), 0, 9).is_ok());
}

#[test]
fn hi_or_lo_left_holding_a_counter_refuses() {
    // The counter equals the LO the anchor has, so only its being a counter's refuses.
    for (put, hi, lo) in [(mtlo(T2), 0, 5), (mthi(T2), 5, 0)] {
        let c = looped(&[bump(A2), vec![put]]);
        let f = with_counter(&c, 5);
        let got = go_hilo(&f, &all(), hi, lo).err();
        assert_eq!(got, Some(Reason::CounterFlow), "{put:#x}");
    }
}

#[test]
fn a_counter_left_in_a_register_the_next_pass_reads_refuses() {
    // t0 is read first (the pass adds it to itself) and ends holding the counter.
    let c = looped(&[vec![addu(T1, T0, ZERO)], bump(A2), vec![or(T0, T2, ZERO)]]);
    // The counter holds what t0 held at the anchor, so the registers agree for this pass only.
    let f = with_counter(&c, 0);
    assert_eq!(go_with(&f, &all()).err(), Some(Reason::CounterFlow));
}

#[test]
fn a_constant_stored_over_a_changing_word_is_not_a_counter() {
    // The pass writes 1 where memory holds 0: not a count, the pass is not at a fixed point.
    let c = looped(&[vec![addiu(T0, ZERO, 1), sw(T0, A2, 0)]]);
    assert_eq!(why(&c, &all()), Reason::NotIdempotent);
}

#[test]
fn a_counter_the_pass_also_reads_for_its_own_use_refuses() {
    // The counter word is the flag the loop waits on: its poll decides the pass.
    let mut c: Vec<u32> = bump(A0);
    c.push(lw(T3, A0, 0));
    c.extend([bne(T3, ZERO, -(c.len() as i32) - 1), nop(), brk()]);
    let mut f = flat(&c);
    f.put(FLAGS, 8, 4);
    let e = prove_with(&f, &all(), &r(), &snap()).err();
    assert_eq!(e, Some(Reason::CounterFlow));
}

#[test]
fn more_counters_than_the_engine_follows_refuse() {
    let mut parts = vec![];
    for k in 0..9 {
        parts.push(vec![lw(T2, A2, 8 * k), addiu(T2, T2, 1), sw(T2, A2, 8 * k)]);
    }
    assert_eq!(why(&looped(&parts), &all()), Reason::NotIdempotent);
    parts.pop();
    assert!(go(&looped(&parts), &all()).is_ok());
}

#[test]
fn a_store_conditional_needs_its_own_link() {
    // No ll.
    let none = looped(&[vec![
        addiu(T1, ZERO, 1),
        sc(T1, A1, 0),
        beql(T1, ZERO, -3),
        nop(),
    ]]);
    assert_eq!(why(&none, &all()), Reason::StoreConditional);
    // Another address.
    let other = looped(&[vec![ll(T2, A1, 0), sc(T2, A2, 0)]]);
    assert_eq!(why(&other, &all()), Reason::StoreConditional);
    // Another size.
    let wide = looped(&[vec![ll(T2, A1, 0), scd(T2, A1, 0)]]);
    assert_eq!(why(&wide, &all()), Reason::StoreConditional);
    // An access between the two.
    for between in [lw(T0, A0, 0), sw(ZERO, SP, 8), sync()] {
        let c = looped(&[vec![ll(T2, A1, 0), between, sc(T2, A1, 0)]]);
        let got = go(&c, &all());
        if between == sync() {
            assert!(got.is_ok(), "a sync does not break a link");
        } else {
            assert_eq!(got.err(), Some(Reason::StoreConditional));
        }
    }
    // A second sc on a link already used.
    let twice = looped(&[vec![ll(T2, A1, 0), sc(T2, A1, 0), sc(T2, A1, 0)]]);
    assert_eq!(why(&twice, &all()), Reason::StoreConditional);
}

#[test]
fn a_link_left_open_or_opened_twice_refuses() {
    // The poll first, then the ll as the last memory access before the branch back.
    let open = vec![
        lw(T3, A0, 0),
        ll(T2, A1, 0),
        beq(T3, ZERO, -3),
        nop(),
        brk(),
    ];
    assert_eq!(why(&open, &all()), Reason::LoadLinked);
    let twice = looped(&[vec![ll(T2, A1, 0), ll(T1, A1, 0), sc(T2, A1, 0)]]);
    assert_eq!(why(&twice, &all()), Reason::LoadLinked);
}

#[test]
fn a_doubleword_link_pairs_with_a_doubleword_store() {
    let ok = looped(&[vec![
        lld(T2, A1, 0),
        scd(T2, A1, 0),
        beql(T2, ZERO, -3),
        nop(),
    ]]);
    assert!(go(&ok, &all()).is_ok());
}

#[test]
fn the_status_register_must_come_back_as_it_was() {
    // Interrupts left on when the pass came in with them on: same; left off: not.
    let off_only = looped(&[irq_off(T0)]);
    assert_eq!(why(&off_only, &all()), Reason::RegsDiffer);
    // Another bit written (KX, bit 7): refused at the write.
    let kx = looped(&[vec![
        mfc0(T0, 12),
        ori(T0, T0, 0x80),
        mtc0(T0, 12),
        xori(T0, T0, 0x80),
        mtc0(T0, 12),
    ]]);
    assert_eq!(why(&kx, &all()), Reason::Cp0Write);
    // The mask changed (and put back is still a write that changes it).
    let im = looped(&[vec![
        mfc0(T0, 12),
        xori(T0, T0, 0x100),
        mtc0(T0, 12),
        xori(T0, T0, 0x100),
        mtc0(T0, 12),
    ]]);
    assert_eq!(why(&im, &all()), Reason::Cp0Write);
    // KSU or EXL: a write that leaves kernel mode or masks everything.
    for bit in [2i32, 4, 8, 16] {
        let c = looped(&[vec![
            mfc0(T0, 12),
            ori(T0, T0, bit),
            mtc0(T0, 12),
            xori(T0, T0, bit),
            mtc0(T0, 12),
        ]]);
        assert_eq!(why(&c, &all()), Reason::Cp0Write, "bit {bit:#x}");
    }
}

#[test]
fn only_status_and_only_the_plain_forms_of_it() {
    // Count, Cause, Compare, EntryHi, Config: reads and writes.
    for reg in [9, 11, 13, 10, 16, 15, 8] {
        let rd = looped(&[vec![mfc0(T0, reg)]]);
        assert_eq!(why(&rd, &all()), Reason::Cp0Read, "mfc0 {reg}");
        let wr = looped(&[vec![mtc0(ZERO, reg)]]);
        assert_eq!(why(&wr, &all()), Reason::Cp0Write, "mtc0 {reg}");
    }
    // dmfc0, dmtc0 and a select other than zero are not the plain Status access.
    assert_eq!(
        why(&looped(&[vec![mfc0(T0, 12) | (1 << 21)]]), &all()),
        Reason::Cp0Read
    );
    assert_eq!(
        why(&looped(&[vec![mtc0(T0, 12) | (1 << 21)]]), &all()),
        Reason::Cp0Write
    );
    assert_eq!(
        why(&looped(&[vec![mfc0(T0, 12) | 1]]), &all()),
        Reason::Cp0Read
    );
    assert_eq!(
        why(&looped(&[vec![mtc0(T0, 12) | 1]]), &all()),
        Reason::Cp0Write
    );
}

#[test]
fn a_status_the_machine_did_not_give_consistently_refuses_any_use_of_it() {
    let c = looped(&[irq_off(T0), irq_on(T0)]);
    let f = flat(&c);
    for s in [
        Snapshot {
            status: 0,
            ..snap()
        },
        Snapshot {
            status: STATUS ^ 0x100,
            ..snap()
        },
        Snapshot {
            status: STATUS | 0x8,
            ..snap()
        },
        Snapshot {
            status: STATUS | 0x2,
            ..snap()
        },
        // The IE bit clear while the snapshot says IE is set.
        Snapshot {
            status: STATUS & !1,
            ..snap()
        },
    ] {
        let e = prove_with(&f, &all(), &r(), &s).err();
        assert_eq!(e, Some(Reason::StatusMismatch), "{:#x}", s.status);
    }
    // A loop that never touches Status does not care what the field holds.
    let none = flat(&idle_loop(3));
    let s = Snapshot {
        status: 0,
        ..snap()
    };
    assert!(prove_with(&none, &all(), &regs(), &s).is_ok());
}

#[test]
fn a_status_value_that_came_from_a_counter_refuses() {
    // The counter holds the Status the anchor has, so the write itself changes nothing.
    let c = looped(&[bump(A2), vec![mtc0(T2, 12)]]);
    let f = with_counter(&c, STATUS as u64);
    assert_eq!(go_with(&f, &all()).err(), Some(Reason::CounterFlow));
}

#[test]
fn a_store_to_code_the_pass_then_fetches_refuses() {
    // The pass overwrites the nop at index 3 with an addiu, runs it, then puts the nop back.
    let back = CODE as i32 - FLAGS as i32;
    let c = looped(&[vec![
        lui(T0, 0x2529), // t0 = addiu t1, t1, 0 (0x25290000)
        sw(T0, A0, back + 12),
        nop(),
        nop(), // index 3: rewritten above
        sw(ZERO, A0, back + 12),
    ]]);
    assert_eq!(why(&c, &all()), Reason::StoreToCode);
}

#[test]
fn an_idempotent_store_into_code_is_fine() {
    // Writing the word memory already holds leaves nothing to fetch differently.
    let mut f = flat(&looped(&[vec![lw(T0, A1, 0), sw(T0, A1, 0)]]));
    f.put(LOCK, 5, 4);
    assert!(prove_with(&f, &all(), &r(), &snap()).is_ok());
}

/// A counter kept in the immediate of an instruction the pass fetches before it stores.
fn self_counting() -> Vec<u32> {
    let back = CODE as i32 - FLAGS as i32;
    vec![
        addiu(T0, ZERO, 0), // the counter: its immediate grows by one each pass
        addiu(T3, ZERO, 3),
        beq(T0, T3, 6), // leaves on the fourth pass
        nop(),
        lw(T1, A0, back),
        addiu(T1, T1, 1),
        sw(T1, A0, back),
        beq(ZERO, ZERO, -8),
        nop(),
        brk(),
    ]
}

#[test]
fn a_counter_stored_over_an_instruction_the_pass_fetches_does_not_park() {
    // The next pass runs another instruction, so no input has to change for the loop to leave.
    let c = self_counting();
    assert_eq!(why(&c, &all()), Reason::StoreToCode);
    assert_eq!(why(&c, &counters_only()), Reason::StoreToCode);
}

#[test]
fn the_self_counting_loop_leaves_without_any_input_changing() {
    let mut m = Machine::new();
    m.load_code(CODE, &self_counting());
    m.gpr[A0 as usize] = KSEG0 + FLAGS;
    m.gpr[SP as usize] = KSEG0 + STACK;
    let exit = KSEG0 + CODE + 4 * 9;
    let mut passes = 0;
    for _ in 0..200 {
        if m.pc == KSEG0 + CODE && m.delay.is_none() {
            passes += 1;
        }
        if m.pc == exit {
            break;
        }
        let s = m.step();
        assert!(!s.excepted && !s.hazard);
    }
    assert_eq!(m.pc, exit, "the loop should leave");
    assert_eq!(passes, 4);
}

#[test]
fn a_counter_through_hi_or_lo_alone_reaches_a_branch() {
    // HI and LO go back to the anchor's zeros, so only the move out carries the counter.
    for (into, out, br) in [
        (mult(T2, T2), mfhi(T0), bne(T0, ZERO, 1)),
        (multu(T2, T2), mflo(T0), beq(T0, ZERO, 1)),
    ] {
        let c = looped(&[bump(A2), vec![into, out, mthi(ZERO), mtlo(ZERO), br, nop()]]);
        let f = with_counter(&c, 5);
        assert_eq!(
            go_with(&f, &all()).err(),
            Some(Reason::CounterFlow),
            "{out:#x}"
        );
    }
}

#[test]
fn a_conditional_move_that_does_not_move_keeps_its_destination_tainted() {
    // t2 holds the counter's old value (7); s1 is 0x2222, so movz leaves t2 alone. The flag
    // already holds 7, so only the taint can refuse the store.
    let c = looped(&[bump(A2), vec![movz(T2, S0, S1), sw(T2, A0, 8)]]);
    let mut f = with_counter(&c, 7);
    f.put(FLAGS + 8, 7, 4);
    assert_eq!(go_with(&f, &all()).err(), Some(Reason::CounterFlow));
}

#[test]
fn a_status_write_to_a_high_bit_refuses() {
    // BEV (bit 22) set and cleared again: no other bit than IE may change, even briefly.
    let c = looped(&[vec![
        mfc0(T0, 12),
        lui(T1, 0x40),
        or(T0, T0, T1),
        mtc0(T0, 12),
        xor(T0, T0, T1),
        mtc0(T0, 12),
    ]]);
    assert_eq!(why(&c, &all()), Reason::Cp0Write);
}

#[test]
fn a_counter_left_in_ra_that_the_next_pass_reads_refuses() {
    // ra is read first and ends holding the counter, which equals ra at the anchor.
    let c = looped(&[vec![addu(T0, RA, ZERO)], bump(A2), vec![or(RA, T2, ZERO)]]);
    let f = with_counter(&c, 0x40);
    let mut regs = r();
    regs.gpr[RA as usize] = 0x40;
    assert_eq!(
        prove_with(&f, &all(), &regs, &snap()).err(),
        Some(Reason::CounterFlow)
    );
}

#[test]
fn an_sc_that_would_fail_and_leave_is_taken_to_succeed() {
    // By design: the loop leaves only if the sc fails, which hardware may never do.
    let c = vec![
        ll(T2, A1, 0),
        sc(T2, A1, 0),
        beq(T2, ZERO, 3),
        nop(),
        beq(ZERO, ZERO, -5),
        nop(),
        brk(),
    ];
    assert!(go(&c, &all()).is_ok());
}

#[test]
fn a_counter_stored_by_sc_into_a_lock_refuses() {
    let c = looped(&[
        bump(A2),
        vec![ll(T0, A1, 0), or(T0, T2, ZERO), sc(T0, A1, 0)],
    ]);
    let mut f = with_counter(&c, 0);
    f.put(LOCK, 0, 4);
    assert_eq!(go_with(&f, &all()).err(), Some(Reason::CounterFlow));
}

#[test]
fn the_difference_of_two_counters_reaching_a_branch_refuses() {
    let c = looped(&[
        bump(A2),
        vec![
            lw(T0, A3, 0),
            addiu(T0, T0, 8),
            sw(T0, A3, 0),
            subu(T1, T0, T2),
            bne(T1, ZERO, 1),
            nop(),
        ],
    ]);
    let mut f = with_counter(&c, 0);
    f.put(CTR2, 8, 4);
    assert_eq!(go_with(&f, &all()).err(), Some(Reason::CounterFlow));
}

#[test]
fn a_comparison_of_a_counter_reaching_a_branch_refuses() {
    let c = looped(&[bump(A2), vec![slt(T0, T2, S0), bne(T0, ZERO, 1), nop()]]);
    let f = with_counter(&c, 7);
    assert_eq!(go_with(&f, &all()).err(), Some(Reason::CounterFlow));
}

/// Run the pass on the simulator for `passes - 1` whole passes and write it in the idle-trace
/// format: a block per instruction with its registers, word and data accesses.
fn trace_of(code: &[u32], passes: usize) -> String {
    let mut m = Machine::new();
    m.load_code(CODE, code);
    m.gpr[A0 as usize] = KSEG0 + FLAGS;
    m.gpr[A1 as usize] = KSEG0 + LOCK;
    m.gpr[A2 as usize] = KSEG0 + CTR;
    m.gpr[SP as usize] = KSEG0 + STACK;
    let mut out = String::from("idle-trace 1\n");
    let mut steps = 0;
    let mut starts = 0;
    while starts < passes {
        if m.pc == KSEG0 + CODE && m.delay.is_none() {
            starts += 1;
        }
        let pa = m.translate(m.pc).unwrap().0;
        let w = m.read_mem(pa, 4) as u32;
        let regs: Vec<String> = m.gpr.iter().map(|v| format!("{v:#x}")).collect();
        // A delay slot is never the start of a block.
        if m.delay.is_none() {
            out += &format!("B {:#x} {pa:#x} 8 k\n", m.pc);
            out += &format!(
                "G {} {:#x} {:#x} {:#x}\n",
                regs.join(" "),
                m.hi,
                m.lo,
                m.status()
            );
        }
        out += &format!("I {:#x} {w:#010x}\n", m.pc);
        // The memory an SC overwrites, before it does.
        let before = (w >> 26 == 56).then(|| {
            let va = m.gpr[(w >> 21 & 31) as usize].wrapping_add(w as i16 as i64 as u64);
            (va, m.read_mem(m.translate(va).unwrap().0, 4))
        });
        let step = m.step();
        assert!(
            !step.excepted && !step.hazard,
            "the simulator stopped at {:#x}",
            step.pc
        );
        if let Some(a) = step.access {
            let val = m.read_mem(a.pa, a.size as usize);
            let kind = match (w >> 26, a.store) {
                (56, _) => "sc",
                (48, _) => "ll",
                (_, true) => "st",
                _ => "ld",
            };
            if let Some((va, old)) = before {
                out += &format!("A sc {va:#x} {:#x} 4 1 1 {old:#x}\n", a.pa);
            }
            out += &format!("A {kind} {:#x} {:#x} {} 1 1 {val:#x}\n", a.va, a.pa, a.size);
        }
        steps += 1;
        assert!(steps < 10_000);
    }
    out
}

#[test]
fn the_engine_parks_a_captured_stock_shaped_pass_at_every_anchor_with_interrupts_on() {
    let code = stock();
    let text = trace_of(&code, 6);
    // Skip the first pass: its stores hit bytes the capture has not shown yet.
    let one_pass = text.lines().filter(|l| l.starts_with("B ")).count() / 5;
    let sum = trace::replay(&text, one_pass + 1, &[]);
    assert!(sum.anchors > 20, "{sum:?}");
    // The IE-off stretch of the pass is no anchor, so every judged anchor is in the
    // stretch the machine would nominate from.
    assert_eq!(sum.count("both", "park"), sum.anchors, "{sum:?}");
    for rules in ["default", "transient", "counters"] {
        assert_eq!(
            sum.count(rules, "refused not-idempotent"),
            sum.anchors,
            "{rules}: {sum:?}"
        );
    }
    let (lo, hi) = sum.inputs.unwrap();
    assert!(lo > 10 && hi >= lo);
}

#[test]
fn a_planted_change_in_the_captured_memory_changes_the_answer() {
    let text = trace_of(&stock(), 6);
    let one_pass = text.lines().filter(|l| l.starts_with("B ")).count() / 5;
    // The flag the loop polls set: the loop would leave. And the counter changed: it parks anyway.
    let flag = trace::replay(&text, one_pass + 1, &[(FLAGS, 4, 1)]);
    assert_eq!(flag.count("both", "park"), 0, "{flag:?}");
    let counter = trace::replay(&text, one_pass + 1, &[(CTR, 4, 0x7fff_ffff)]);
    assert_eq!(
        counter.count("both", "park"),
        counter.anchors,
        "{counter:?}"
    );
}
