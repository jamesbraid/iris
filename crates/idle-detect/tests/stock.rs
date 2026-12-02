//! Loops shaped like a stock kernel's idle pass: Status toggled to mask interrupts, a lock
//! taken and released with LL/SC, counters that grow each pass. What each rule accepts, what
//! it refuses and why.

mod common;

use common::asm::*;
use common::*;
use idle_detect::{Config, Reason, Regs, Snapshot};

const LOCK: u64 = FLAGS + 0x100;
const CTR: u64 = FLAGS + 0x200;
const CTR2: u64 = FLAGS + 0x300;
const AT: u32 = 1;

fn all() -> Config {
    Config {
        transient_stores: true,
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

/// The pass: `parts` in order, then the poll that ends the loop when a0's flag is set. The
/// loop leaves its branch and slot to the last two words.
fn looped(parts: &[Vec<u32>]) -> Vec<u32> {
    let mut c: Vec<u32> = parts.concat();
    c.push(lw(T3, A0, 0));
    let back = -(c.len() as i32) - 1;
    c.extend([beq(T3, ZERO, back), nop(), brk()]);
    c
}

fn go(code: &[u32], cfg: &Config) -> Result<Park, Reason> {
    prove_with(&flat(code), cfg, &r(), &snap())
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
        assert_eq!(e, Some(Reason::Cp0Read), "{:#x}", s.status);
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
