//! The proof from state on synthetic loops: what parks, what refuses and why.

mod common;

use common::asm::*;
use common::*;
use idle_detect::{AccessKind, Config, Policy, Reason, Regs, Snapshot};

fn refusal(f: &Flat, r: &Regs) -> Reason {
    prove(f, r).expect_err("expected a refusal")
}

// lw t0,0(a0); sw t1,8(a0); beq t0,zero,-3; nop
fn wait_loop() -> Vec<u32> {
    vec![lw(T0, A0, 0), sw(T1, A0, 8), beq(T0, ZERO, -3), nop()]
}

#[test]
fn a_wait_with_an_idempotent_store_parks_on_every_word_it_touched() {
    let mut f = flat(&wait_loop());
    f.put(FLAGS + 8, 5, 4);
    let mut r = regs();
    r.gpr[T1 as usize] = 5;
    let p = prove(&f, &r).unwrap();
    let mut words: Vec<u64> = p.inputs().iter().map(|i| i.word).collect();
    words.sort();
    // The two words holding the instructions, the polled word and the stored word.
    assert_eq!(words, [CODE, CODE + 8, FLAGS, FLAGS + 8]);
    assert!(!p.stale(|w| f.word(w).unwrap()));
}

#[test]
fn a_store_that_changes_memory_refuses() {
    let mut f = flat(&wait_loop());
    f.put(FLAGS + 8, 5, 4);
    let mut r = regs();
    r.gpr[T1 as usize] = 6;
    assert_eq!(refusal(&f, &r), Reason::NotIdempotent);
}

#[test]
fn a_loop_that_leaves_never_comes_back() {
    let mut f = flat(&wait_loop());
    f.put(FLAGS, 1, 4);
    f.put(FLAGS + 8, 5, 4);
    let mut r = regs();
    r.gpr[T1 as usize] = 5;
    assert_eq!(refusal(&f, &r), Reason::NoRepeat);
}

#[test]
fn an_instruction_budget_ends_a_long_pass() {
    let f = flat(&idle_loop(10));
    let cfg = Config {
        max_insns: 10,
        ..Config::default()
    };
    let e = prove_with(&f, &cfg, &regs(), &snap()).err();
    assert_eq!(e, Some(Reason::NoRepeat));
}

#[test]
fn only_one_visit_to_the_anchor_is_judged() {
    // addiu t0,t0,1: a counter; xori t0,t0,1: a toggle that repeats every second pass.
    for body in [addiu(T0, T0, 1), xori(T0, T0, 1)] {
        let f = flat(&[body, beq(ZERO, ZERO, -2), nop()]);
        assert_eq!(refusal(&f, &regs()), Reason::RegsDiffer);
    }
}

#[test]
fn a_register_written_before_it_is_read_may_differ() {
    // t0 is loaded each pass and t1 is scratch: neither decides the next pass.
    let f = flat(&[lw(T0, A0, 0), addiu(T1, T0, 1), beq(T0, ZERO, -3), nop()]);
    assert!(prove(&f, &regs()).is_ok());
}

#[test]
fn a_refused_instruction_names_its_reason() {
    let cases = [
        (mfc0(T0, 9), Reason::Cp0Read),
        (mtc0(T0, 12), Reason::Cp0Write),
        (ll(T0, A0, 0), Reason::LoadLinked),
        (sc(T0, A0, 0), Reason::StoreConditional),
        (cache(0, A0, 0), Reason::CacheInstruction),
        (tlbp(), Reason::Tlb),
        (eret(), Reason::Eret),
        (wait(), Reason::Wait),
        (syscall(), Reason::Trap),
        (brk(), Reason::Trap),
        (teq(ZERO, ZERO), Reason::Trap),
        (lwc1(0, A0, 0), Reason::Fp),
        (lwl(T0, A0, 0), Reason::Unaligned),
        (lw(T0, A0, 2), Reason::ExceptionAddress),
        (lh(T0, A0, 1), Reason::ExceptionAddress),
        (sd(T0, A0, 4), Reason::ExceptionAddress),
        (add(T0, T0, T0), Reason::ExceptionArithmetic),
        (addi(T0, T0, 1), Reason::ExceptionArithmetic),
        (div(T0, ZERO), Reason::ExceptionArithmetic),
        (0x7000_0000, Reason::UnknownInsn),
    ];
    for (insn, why) in cases {
        let mut r = regs();
        r.gpr[T0 as usize] = 0x7fff_ffff;
        let f = flat(&[insn, beq(ZERO, ZERO, -2), nop()]);
        assert_eq!(refusal(&f, &r), why, "{insn:#010x}");
    }
}

#[test]
fn a_prefetch_and_a_sync_are_not_refused() {
    let f = flat(&[pref(A0, 0), sync(), lw(T0, A0, 0), beq(T0, ZERO, -4), nop()]);
    assert!(prove(&f, &regs()).is_ok());
}

#[test]
fn k0_and_k1_may_be_scratch_but_not_an_input() {
    let mut ok = flat(&[addiu(K0, ZERO, 1), lw(T0, A0, 0), beq(T0, K0, -3), nop()]);
    ok.put(FLAGS, 1, 4);
    assert!(prove(&ok, &regs()).is_ok());
    let bad = flat(&[lw(T0, A0, 0), beq(T0, K0, -2), nop()]);
    assert_eq!(refusal(&bad, &regs()), Reason::K0K1);
}

#[test]
fn a_branch_in_a_delay_slot_refuses() {
    let f = flat(&[beq(ZERO, ZERO, 1), beq(ZERO, ZERO, -3), nop()]);
    assert_eq!(refusal(&f, &regs()), Reason::UnknownInsn);
}

#[test]
fn a_likely_branch_not_taken_skips_its_slot() {
    // The slot would store a changed value; skipped, the loop is clean.
    let mut f = flat(&[beql(A0, ZERO, 1), sw(S0, SP, 0), beq(ZERO, ZERO, -3), nop()]);
    f.put(STACK, 0, 4);
    assert!(prove(&f, &regs()).is_ok());
}

#[test]
fn the_state_the_machine_reports_is_gated_first() {
    let f = flat(&idle_loop(3));
    type Gate = (fn(&mut Snapshot), Reason);
    let gates: [Gate; 7] = [
        (|s| s.kernel = false, Reason::UserMode),
        (|s| s.ie = false, Reason::IeOff),
        (|s| s.im = 0, Reason::MaskZero),
        (|s| s.pending = 0x04, Reason::Pending),
        (|s| s.exl = true, Reason::ExceptionLevel),
        (|s| s.delay_slot = true, Reason::DelaySlot),
        (|s| s.watch = true, Reason::Watch),
    ];
    for (apply, why) in gates {
        let mut s = snap();
        apply(&mut s);
        let e = prove_with(&f, &cfg(), &regs(), &s);
        assert_eq!(e.err(), Some(why));
    }
    let mut held = flat(&idle_loop(3));
    held.hold = true;
    assert_eq!(refusal(&held, &regs()), Reason::Denied);
}

#[test]
fn memory_the_machine_will_not_vouch_for_refuses() {
    let mut r = regs();
    r.gpr[A1 as usize] = KSEG1 + FLAGS;
    // A poll through an uncached address, then a device page and one unmapped.
    let uncached = flat(&[lw(T0, A1, 0), beq(T0, ZERO, -2), nop()]);
    assert_eq!(refusal(&uncached, &r), Reason::Uncached);
    let mut device = flat(&idle_loop(2));
    device.refuse.push((FLAGS..FLAGS + 8, Reason::Device));
    assert_eq!(refusal(&device, &regs()), Reason::Device);
    let mut code_in_device = flat(&idle_loop(2));
    code_in_device.refuse.push((CODE..CODE + 4, Reason::Device));
    assert_eq!(refusal(&code_in_device, &regs()), Reason::Device);
    r.gpr[A1 as usize] = 0x1234;
    let unmapped = flat(&[lw(T0, A1, 0), beq(T0, ZERO, -2), nop()]);
    assert_eq!(refusal(&unmapped, &r), Reason::Fault);
}

#[test]
fn a_store_is_translated_as_a_store() {
    // The page is readable but clean: the same address loads fine and its store faults.
    let mut f = flat(&idle_loop(2));
    f.clean_pages.push(STACK..STACK + 0x100);
    assert_eq!(refusal(&f, &regs()), Reason::Fault);
    let kinds = f.seen.borrow();
    assert!(kinds.contains(&(KSEG0 + STACK + 8, AccessKind::Store)));
    assert!(kinds.contains(&(anchor(), AccessKind::Fetch)));
    assert!(kinds.contains(&(KSEG0 + FLAGS, AccessKind::Load)));
}

// lw t0,0(a0); lw t1,off(sp); sw t2,off(sp); sw t1,off(sp); beq t0,zero,loop; nop
fn save_overwrite_restore(off: i32) -> Vec<u32> {
    vec![
        lw(T0, A0, 0),
        lw(T1, SP, off),
        sw(T2, SP, off),
        sw(T1, SP, off),
        beq(T0, ZERO, -5),
        nop(),
    ]
}

#[test]
fn a_byte_may_change_and_come_back_only_within_the_stack_window() {
    // The window is sp-1024 up to sp+1024. A word at either edge is inside, one past is not.
    for (off, inside) in [
        (0, true),
        (1020, true),
        (-1024, true),
        (1024, false),
        (-1028, false),
    ] {
        let mut f = flat(&save_overwrite_restore(off));
        f.put(STACK + 4, 9, 4);
        let mut r = regs();
        r.gpr[T2 as usize] = 7;
        let got = prove(&f, &r);
        if inside {
            assert!(got.is_ok(), "offset {off}");
        } else {
            assert_eq!(got.err(), Some(Reason::NotIdempotent), "offset {off}");
        }
    }
}

#[test]
fn a_doubleword_is_inside_the_window_only_if_all_of_it_is() {
    // A window of 1020 bytes cuts the doubleword at sp+1016 in half.
    let mut f = flat(&[lw(T0, A0, 0), sd(T2, SP, 1016), beq(T0, ZERO, -3), nop()]);
    f.put(STACK + 1016, 7, 8);
    let mut r = regs();
    r.gpr[T2 as usize] = 7;
    let cfg = Config {
        stack_window: 1020,
        ..cfg()
    };
    let go = |f: &Flat, r: &Regs| prove_with(f, &cfg, r, &snap());
    assert!(go(&f, &r).is_ok(), "an idempotent store needs no window");
    r.gpr[T2 as usize] = 8;
    assert_eq!(go(&f, &r).err(), Some(Reason::NotIdempotent));
}

#[test]
fn the_irix_shaped_idle_loop_parks_on_ten_lines() {
    let f = flat(&idle_loop(10));
    let p = prove(&f, &regs()).unwrap();
    let lines: std::collections::BTreeSet<u64> = p
        .inputs()
        .iter()
        .filter(|i| (FLAGS..FLAGS + 0x1000).contains(&i.word))
        .map(|i| i.word / 128)
        .collect();
    assert_eq!(lines.len(), 10);
    // Two stack stores are inputs too: the poller watches that nobody changes them.
    assert!(p.inputs().iter().any(|i| i.word == STACK + 8));
    assert!(p.inputs().iter().any(|i| i.word == STACK + 16));
}

#[test]
fn a_changed_input_makes_the_park_stale_and_an_unread_byte_does_not() {
    let f = flat(&idle_loop(4));
    let p = prove(&f, &regs()).unwrap();
    assert!(!p.stale(|w| f.word(w).unwrap()));
    // The polled word is read as a 4-byte word at offset 0: its upper half is not an input.
    let mut g = flat(&idle_loop(4));
    g.put(FLAGS + 4, 0xff, 4);
    assert!(!p.stale(|w| g.word(w).unwrap()));
    for pa in [FLAGS + 3, FLAGS + 128, STACK + 8, CODE + 4] {
        let mut g = flat(&idle_loop(4));
        g.put(pa, 0xff, 1);
        assert!(p.stale(|w| g.word(w).unwrap()), "{pa:#x}");
    }
}

#[test]
fn a_pass_that_touches_more_words_than_a_park_lists_refuses() {
    let polls = |n: i32| {
        let mut code: Vec<u32> = (0..n).map(|k| lw(T0, A0, 8 * k)).collect();
        code.extend([beq(T0, ZERO, -(n + 1)), nop()]);
        flat(&code)
    };
    assert!(prove(&polls(300), &regs()).is_ok());
    assert_eq!(refusal(&polls(400), &regs()), Reason::OverCapacity);
}

#[test]
fn unmapped_jump_targets_fault() {
    let f = flat(&[jr(T1), nop()]);
    let mut r = regs();
    r.gpr[T1 as usize] = 0x1234;
    assert_eq!(refusal(&f, &r), Reason::Fault);
}

/// Each case leaves its result in t2 and loops while it equals the expected value in a2,
/// so the loop parks only if the interpreter computes what the manual says.
#[test]
fn the_interpreter_computes_what_the_manual_says() {
    const NEG1: u64 = u64::MAX;
    const SX: u64 = 0xffff_ffff_8000_0000;
    // (instructions, a0, a1, expected t2, HI and LO the instructions leave: a pass that
    // changes them is not at a fixed point, so they start there)
    type Case = (Vec<u32>, u64, u64, u64, (u64, u64));
    let alu = |body: Vec<u32>, a0, a1, want| -> Case { (body, a0, a1, want, (0, 0)) };
    let cases: Vec<Case> = vec![
        alu(vec![addu(T2, A0, A1)], 0x7fff_ffff, 1, SX),
        alu(vec![subu(T2, A0, A1)], 0, 1, NEG1),
        alu(vec![daddu(T2, A0, A1)], 0x7fff_ffff, 1, 0x8000_0000),
        alu(vec![dsubu(T2, A0, A1)], 0, 1, NEG1),
        alu(vec![sll(T2, A1, 31)], 0, 1, SX),
        alu(vec![srl(T2, A1, 4)], 0, SX, 0x0800_0000),
        alu(vec![sra(T2, A1, 4)], 0, SX, 0xffff_ffff_f800_0000),
        alu(vec![dsll32(T2, A1, 0)], 0, 1, 1 << 32),
        alu(vec![dsrl32(T2, A1, 0)], 0, 1 << 63, 1 << 31),
        alu(vec![dsra32(T2, A1, 0)], 0, 1 << 63, SX),
        alu(vec![dsllv(T2, A0, A1)], 63, 1, 1 << 63),
        alu(vec![dsrlv(T2, A0, A1)], 63, 1 << 63, 1),
        alu(vec![dsrav(T2, A0, A1)], 63, 1 << 63, NEG1),
        alu(vec![slt(T2, A0, A1)], NEG1, 1, 1),
        alu(vec![sltu(T2, A0, A1)], NEG1, 1, 0),
        alu(vec![slti(T2, A0, -1)], NEG1 - 15, 0, 1),
        alu(vec![sltiu(T2, A0, -1)], NEG1 - 15, 0, 1),
        // An immediate is sign-extended, then compared as unsigned: 5 is below 2^64 - 1.
        alu(vec![sltiu(T2, A0, -1)], 5, 0, 1),
        alu(vec![daddiu(T2, A0, -1)], 10, 0, 9),
        // The slot of a branch not taken runs once; of a likely branch not taken, never.
        alu(
            vec![addu(T2, ZERO, ZERO), bne(ZERO, ZERO, 1), addiu(T2, T2, 1)],
            0,
            0,
            1,
        ),
        alu(
            vec![addu(T2, ZERO, ZERO), beql(ZERO, A0, 1), addiu(T2, T2, 1)],
            1,
            0,
            0,
        ),
        // A call leaves the address of the instruction after its slot in ra.
        alu(
            vec![jal((CODE as u32 + 8) >> 2), nop(), addu(T2, RA, ZERO)],
            0,
            0,
            KSEG0 + CODE + 8,
        ),
        alu(
            vec![jalr(RA, A0), nop(), addu(T2, RA, ZERO)],
            KSEG0 + CODE + 8,
            0,
            KSEG0 + CODE + 8,
        ),
        alu(
            vec![bgezal(A0, 1), nop(), addu(T2, RA, ZERO)],
            0,
            0,
            KSEG0 + CODE + 8,
        ),
        // A load after a store in the same pass sees the stored value, and the pass
        // restores the original: 0x2222 is what the stack slot holds.
        alu(
            vec![
                lw(T1, SP, 16),
                addiu(T0, ZERO, 7),
                sw(T0, SP, 16),
                lw(T2, SP, 16),
                sw(T1, SP, 16),
            ],
            0,
            0,
            7,
        ),
        alu(
            vec![ori(T2, A0, 0xffff)],
            0xffff_ffff_0000_0000,
            0,
            0xffff_ffff_0000_ffff,
        ),
        alu(vec![andi(T2, A0, 0xff00)], NEG1, 0, 0xff00),
        alu(vec![nor(T2, A0, A1)], 0xf0, 0x0f, !0xffu64),
        alu(vec![lui(T2, 0x8000)], 0, 0, SX),
        alu(vec![movz(T2, A0, A1)], 7, 0, 7),
        alu(vec![movn(T2, A0, A1)], 7, 1, 7),
        (
            vec![mult(A0, A1), mflo(T2)],
            NEG1,
            3,
            NEG1 - 2,
            (NEG1, NEG1 - 2),
        ),
        (
            vec![mult(A0, A1), mfhi(T2)],
            NEG1,
            3,
            NEG1,
            (NEG1, NEG1 - 2),
        ),
        (
            vec![multu(A0, A1), mflo(T2)],
            0xffff_ffff,
            2,
            NEG1 - 1,
            (1, NEG1 - 1),
        ),
        (
            vec![multu(A0, A1), mfhi(T2)],
            0xffff_ffff,
            2,
            1,
            (1, NEG1 - 1),
        ),
        // 0xffffffff * 0xffffffff = 0xfffffffe_00000001: each half is sign-extended.
        (
            vec![multu(A0, A1), mfhi(T2)],
            NEG1,
            NEG1,
            NEG1 - 1,
            (NEG1 - 1, 1),
        ),
        (
            vec![div(A0, A1), mflo(T2)],
            NEG1 - 6,
            2,
            NEG1 - 2,
            (NEG1, NEG1 - 2),
        ),
        (
            vec![div(A0, A1), mfhi(T2)],
            NEG1 - 6,
            2,
            NEG1,
            (NEG1, NEG1 - 2),
        ),
        (vec![divu(A0, A1), mfhi(T2)], 7, 2, 1, (1, 3)),
        (vec![dmultu(A0, A1), mfhi(T2)], NEG1, 2, 1, (1, NEG1 - 1)),
        (
            vec![ddivu(A0, A1), mflo(T2)],
            NEG1,
            2,
            NEG1 >> 1,
            (1, NEG1 >> 1),
        ),
    ];
    for (n, (body, a0, a1, want, (hi, lo))) in cases.into_iter().enumerate() {
        let mut code = body.clone();
        code.extend([
            xor(T3, T2, A2),
            beq(T3, ZERO, -(code.len() as i32 + 2)),
            nop(),
        ]);
        let mut r = regs();
        (r.gpr[A0 as usize], r.gpr[A1 as usize], r.gpr[A2 as usize]) = (a0, a1, want);
        (r.hi, r.lo) = (hi, lo);
        // Whatever t2 held before is dead.
        r.gpr[T2 as usize] = 0xdead;
        assert!(prove(&flat(&code), &r).is_ok(), "case {n}: {body:x?}");
        r.gpr[A2 as usize] = want ^ 1;
        assert_eq!(
            refusal(&flat(&code), &r),
            Reason::NoRepeat,
            "case {n} (control)"
        );
    }
}

/// Loads and stores move the bytes a big-endian memory holds, in the lanes they name.
#[test]
fn loads_and_stores_use_the_big_endian_lanes() {
    let word = 0x80ff_1234_f0de_bc9a_u64;
    let ext = |v: i64| v as u64;
    let loads: [(u32, u64); 9] = [
        (lb(T2, A0, 0), ext(-128)),
        (lbu(T2, A0, 0), 0x80),
        (lh(T2, A0, 0), ext(-0x7f01)),
        (lhu(T2, A0, 2), 0x1234),
        (lw(T2, A0, 0), ext(0x80ff_1234_u32 as i32 as i64)),
        (lwu(T2, A0, 4), 0xf0de_bc9a),
        (lw(T2, A0, 4), ext(0xf0de_bc9a_u32 as i32 as i64)),
        (ld(T2, A0, 0), word),
        (lb(T2, A0, 5), ext(-34)),
    ];
    for (n, (insn, want)) in loads.into_iter().enumerate() {
        let code = [insn, xor(T3, T2, A2), beq(T3, ZERO, -3), nop()];
        let mut f = flat(&code);
        f.put(FLAGS, word, 8);
        let mut r = regs();
        r.gpr[A2 as usize] = want;
        assert!(prove(&f, &r).is_ok(), "load {n}");
    }
    // A store of the bytes memory already holds is clean; one lane different is not.
    let stores: [(u32, u64); 4] = [
        (sb(T2, A0, 3), 0x34),
        (sh(T2, A0, 2), 0x1234),
        (sw(T2, A0, 4), 0xf0de_bc9a),
        (sd(T2, A0, 0), word),
    ];
    for (n, (insn, same)) in stores.into_iter().enumerate() {
        let mut f = flat(&[insn, lw(T0, A0, 16), beq(T0, ZERO, -3), nop()]);
        f.put(FLAGS, word, 8);
        let mut r = regs();
        r.gpr[T2 as usize] = same;
        assert!(prove(&f, &r).is_ok(), "store {n}");
        r.gpr[T2 as usize] = same ^ 1;
        assert_eq!(refusal(&f, &r), Reason::NotIdempotent, "store {n} changed");
    }
}

/// `if a0 <cond> then t2 = 2 else t2 = 1`: the branch at the top, then the epilogue.
fn which_way(branch: u32, a0: u64) -> bool {
    let code = [
        branch,
        nop(),
        addiu(T2, ZERO, 1),
        beq(ZERO, ZERO, 2),
        nop(),
        addiu(T2, ZERO, 2),
        xor(T3, T2, A2),
        beq(T3, ZERO, -8),
        nop(),
    ];
    let mut r = regs();
    r.gpr[A0 as usize] = a0;
    r.gpr[A2 as usize] = 2;
    prove(&flat(&code), &r).is_ok()
}

#[test]
fn a_branch_is_taken_on_the_sign_of_its_register_as_the_manual_says() {
    const NEG1: u64 = u64::MAX;
    // (branch with its target at the `addiu t2,zero,2`, a0 = -1, 0, 1: taken?)
    let rows: [(u32, [bool; 3]); 4] = [
        (blez(A0, 4), [true, true, false]),
        (bgtz(A0, 4), [false, false, true]),
        (bltz(A0, 4), [true, false, false]),
        (bgez(A0, 4), [false, true, true]),
    ];
    for (branch, taken) in rows {
        for (a0, want) in [NEG1, 0, 1].into_iter().zip(taken) {
            assert_eq!(which_way(branch, a0), want, "{branch:#010x} a0={a0:#x}");
        }
    }
}

#[test]
fn registers_other_than_the_stack_pointer_close_the_pass_too() {
    // HI alone, LO alone and r31 alone each make a pass that is not a fixed point.
    let mut r = regs();
    r.gpr[A0 as usize] = 5;
    for body in [mthi(A0), mtlo(A0), addiu(RA, RA, 4)] {
        let f = flat(&[body, beq(ZERO, ZERO, -2), nop()]);
        assert_eq!(refusal(&f, &r), Reason::RegsDiffer, "{body:#010x}");
    }
}

#[test]
fn the_instruction_budget_is_exact() {
    // A pass of 6 instructions (two nops, the branch, its slot, ...) needs a budget of 6.
    let f = flat(&[nop(), nop(), nop(), nop(), beq(ZERO, ZERO, -5), nop()]);
    let with = |max_insns| Config { max_insns, ..cfg() };
    assert!(prove_with(&f, &with(6), &regs(), &snap()).is_ok());
    assert_eq!(
        prove_with(&f, &with(5), &regs(), &snap()).err(),
        Some(Reason::NoRepeat)
    );
}

#[test]
fn a_jump_to_a_misaligned_address_refuses() {
    let mut r = regs();
    r.gpr[A0 as usize] = KSEG0 + CODE + 2;
    let f = flat(&[jr(A0), nop()]);
    assert_eq!(refusal(&f, &r), Reason::ExceptionAddress);
}

#[test]
fn register_zero_reads_as_zero_whatever_the_caller_passes() {
    let mut r = regs();
    r.gpr[0] = 1;
    assert!(prove(&flat(&wait_loop()), &r).is_ok());
}

/// Save, overwrite and restore the byte at `sp + off` (it holds 0 in the flat memory).
fn byte_save_restore(off: i32) -> Vec<u32> {
    vec![
        lw(T0, A0, 0),
        lbu(T1, SP, off),
        sb(T2, SP, off),
        sb(T1, SP, off),
        beq(T0, ZERO, -5),
        nop(),
    ]
}

#[test]
fn the_window_ends_at_the_byte_it_names() {
    // sp-1024 is the first byte inside, sp+1023 the last.
    let mut r = regs();
    r.gpr[T2 as usize] = 7;
    for (off, inside) in [(-1025, false), (-1024, true), (1023, true), (1024, false)] {
        let got = prove(&flat(&byte_save_restore(off)), &r);
        assert_eq!(got.is_ok(), inside, "offset {off}");
        if !inside {
            assert_eq!(got.err(), Some(Reason::NotIdempotent), "offset {off}");
        }
    }
}

#[test]
fn a_restored_doubleword_must_lie_wholly_inside_the_window() {
    // A window of 1028 ends in the middle of the doubleword at sp+1024.
    let cfg = Config {
        stack_window: 1028,
        ..cfg()
    };
    let code = |off| {
        flat(&[
            lw(T0, A0, 0),
            ld(T1, SP, off),
            sd(T2, SP, off),
            sd(T1, SP, off),
            beq(T0, ZERO, -5),
            nop(),
        ])
    };
    let mut r = regs();
    r.gpr[T2 as usize] = 7;
    assert!(prove_with(&code(1016), &cfg, &r, &snap()).is_ok());
    assert_eq!(
        prove_with(&code(1024), &cfg, &r, &snap()).err(),
        Some(Reason::NotIdempotent)
    );
}

#[test]
fn a_stack_at_the_top_of_memory_or_the_largest_window_does_not_overflow() {
    // sd at 0xffff_ffff_ffff_fff8 ends at the last byte of the address space.
    let mut f = flat(&[
        lw(T0, A0, 0),
        ld(T1, SP, 0),
        sd(T2, SP, 0),
        sd(T1, SP, 0),
        beq(T0, ZERO, -5),
        nop(),
    ]);
    f.alias.push((0xffff_ffff_ffff_f000, 0x1000, STACK));
    let mut r = regs();
    r.gpr[SP as usize] = 0xffff_ffff_ffff_fff8;
    r.gpr[T2 as usize] = 7;
    assert!(prove(&f, &r).is_ok());
    // The largest window cannot be doubled: it must not panic in a build that checks overflow.
    let largest = Config {
        stack_window: u64::MAX,
        ..cfg()
    };
    let _ = prove_with(&f, &largest, &r, &snap());
}

#[test]
fn a_translation_that_moves_the_low_address_bits_refuses() {
    // The machine maps 0x1_0000_0000 onto a physical address 6 bytes into the flag word.
    let mut f = flat(&[lw(T0, A0, 0), beq(T0, ZERO, -2), nop()]);
    f.alias.push((0x1_0000_0000, 0x1000, FLAGS + 6));
    let mut r = regs();
    r.gpr[A0 as usize] = 0x1_0000_0000;
    assert_eq!(refusal(&f, &r), Reason::Device);
}
