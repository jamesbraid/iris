//! Shared test kit: assembler, a flat memory the proof reads, and the synthetic loops.
#![allow(dead_code)]

pub mod asm;
pub mod fuzz;
pub mod oracle;
pub mod sim;
pub mod trace;

use asm::*;
use idle_detect::{AccessKind, Config, Engine, Input, Outcome, Policy, Reason, Regs, Snapshot};
use std::cell::RefCell;
use std::ops::Range;

pub const KSEG0: u64 = 0xffff_ffff_8000_0000;
pub const KSEG1: u64 = 0xffff_ffff_a000_0000;
pub const MEM: usize = 0x2_0000;
pub const CODE: u64 = 0x2000;
pub const FLAGS: u64 = 0x4000;
pub const STACK: u64 = 0x9000;
/// Status for `snap()`: kernel mode, IE set, line 7 unmasked.
pub const STATUS: u32 = 0x8001;

/// Big-endian RAM at physical 0 seen through KSEG0 (cached) and KSEG1 (uncached), with
/// ranges the machine refuses, ranges it has not marked dirty, and a log of translations.
pub struct Flat {
    pub mem: Vec<u8>,
    pub hold: bool,
    pub refuse: Vec<(Range<u64>, Reason)>,
    pub clean_pages: Vec<Range<u64>>,
    /// Virtual windows mapped straight to a physical address: (va, length, pa).
    pub alias: Vec<(u64, u64, u64)>,
    pub seen: RefCell<Vec<(u64, AccessKind)>>,
}

impl Flat {
    pub fn new() -> Flat {
        Flat {
            mem: vec![0; MEM],
            hold: false,
            refuse: vec![],
            clean_pages: vec![],
            alias: vec![],
            seen: RefCell::default(),
        }
    }

    pub fn put(&mut self, pa: u64, v: u64, n: usize) {
        self.mem[pa as usize..][..n].copy_from_slice(&v.to_be_bytes()[8 - n..]);
    }

    pub fn code(&mut self, words: &[u32]) {
        for (k, w) in words.iter().enumerate() {
            self.put(CODE + 4 * k as u64, *w as u64, 4);
        }
    }
}

impl Policy for Flat {
    fn translate(&self, va: u64, kind: AccessKind) -> Result<u64, Reason> {
        self.seen.borrow_mut().push((va, kind));
        let pa = match va {
            v if self.alias.iter().any(|&(s, n, _)| v.wrapping_sub(s) < n) => {
                let &(s, _, p) = self
                    .alias
                    .iter()
                    .find(|&&(s, n, _)| v.wrapping_sub(s) < n)
                    .unwrap();
                p + (v - s)
            }
            v if (KSEG0..KSEG1).contains(&v) => v - KSEG0,
            v if (KSEG1..KSEG1 + 0x2000_0000).contains(&v) => return Err(Reason::Uncached),
            _ => return Err(Reason::Fault),
        };
        if pa >= MEM as u64 {
            return Err(Reason::Fault);
        }
        if let Some((_, why)) = self.refuse.iter().find(|(r, _)| r.contains(&pa)) {
            return Err(*why);
        }
        if kind == AccessKind::Store && self.clean_pages.iter().any(|r| r.contains(&pa)) {
            return Err(Reason::Fault);
        }
        Ok(pa)
    }

    fn word(&self, pa: u64) -> Option<u64> {
        let b = self.mem.get(pa as usize..pa as usize + 8)?;
        Some(u64::from_le_bytes(b.try_into().unwrap()))
    }

    fn allow_park(&self, _: &Snapshot) -> bool {
        !self.hold
    }
}

pub fn anchor() -> u64 {
    KSEG0 + CODE
}

/// a0 points at the flag area, sp at the stack; s0 and s1 hold what the loops store.
pub fn regs() -> Regs {
    let mut r = Regs::default();
    r.gpr[A0 as usize] = KSEG0 + FLAGS;
    r.gpr[SP as usize] = KSEG0 + STACK;
    r.gpr[S0 as usize] = 0x1111;
    r.gpr[S1 as usize] = 0x2222;
    r
}

/// Kernel mode, interrupts on, one line unmasked, nothing pending.
pub fn snap() -> Snapshot {
    Snapshot {
        pc: anchor(),
        kernel: true,
        ie: true,
        im: 0x80,
        status: STATUS,
        ..Snapshot::default()
    }
}

/// A flat memory holding `code` at the anchor and the stack slots the loops store.
pub fn flat(code: &[u32]) -> Flat {
    let mut f = Flat::new();
    f.code(code);
    f.put(STACK + 8, 0x1111, 4);
    f.put(STACK + 16, 0x2222, 4);
    f
}

/// A budget that ends a loop that leaves before its zeroed code touches more words than a
/// park lists.
pub fn cfg() -> Config {
    Config {
        max_insns: 600,
        ..Config::default()
    }
}

/// What a park waits on, copied out of the engine's outcome, and how many of its words are
/// counters it leaves frozen (`Engine::park_counters`).
#[derive(Debug)]
pub struct Park(pub Vec<Input>, pub usize);

impl Park {
    pub fn inputs(&self) -> &[Input] {
        &self.0
    }

    /// Does memory, read through `read8`, differ from an input?
    pub fn stale<F: FnMut(u64) -> u64>(&self, mut read8: F) -> bool {
        self.0.iter().any(|i| i.differs(read8(i.word)))
    }
}

/// Prove the loop at `s.pc` once, as a fresh engine's first proof.
pub fn prove_with<P: Policy>(f: &P, cfg: &Config, r: &Regs, s: &Snapshot) -> Result<Park, Reason> {
    let mut e = Engine::new(*cfg);
    let inputs = match e.prove(f, r, s) {
        Outcome::Park(i) => i.to_vec(),
        Outcome::Retry(why) | Outcome::Stop(why) => return Err(why),
    };
    Ok(Park(inputs, e.park_counters()))
}

pub fn prove(f: &Flat, r: &Regs) -> Result<Park, Reason> {
    prove_with(f, &cfg(), r, &snap())
}

/// An idle loop of the shape IRIX shows: pure kernel code that polls `lines`
/// distinct 128-byte lines, stores two stack slots that already hold the value, and
/// branches back while every flag is zero. No uncached access, LL/SC, CP0, CACHE or FP.
pub fn idle_loop(lines: usize) -> Vec<u32> {
    let mut c = vec![lw(T3, A0, 0)];
    for k in 1..lines as i32 {
        c.push(lw(T0, A0, 128 * k));
        c.push(or(T3, T3, T0));
    }
    c.extend([sw(S0, SP, 8), sw(S1, SP, 16)]);
    let back = -(c.len() as i32) - 1;
    c.extend([beq(T3, ZERO, back), nop(), brk()]);
    c
}

/// One loop, one state and the answer the proof must give: a refusal, or a park that lists
/// the words in `lists`.
pub struct Case {
    pub name: String,
    pub cfg: Config,
    pub flat: Flat,
    pub regs: Regs,
    pub snap: Snapshot,
    pub want: Option<Reason>,
    pub lists: Vec<u64>,
}

/// Every refusal the proof has, once, and the parks that sit beside them.
pub fn cases() -> Vec<Case> {
    let mut v = vec![];
    let mut push = |name: &str, flat: Flat, regs: Regs, snap: Snapshot, want: Option<Reason>| {
        let name = name.to_string();
        v.push(Case {
            name,
            cfg: cfg(),
            flat,
            regs,
            snap,
            want,
            lists: vec![],
        });
    };
    let looped = |insn: u32| flat(&[insn, beq(ZERO, ZERO, -2), nop()]);
    let mut r = regs();
    r.gpr[T0 as usize] = 0x7fff_ffff;
    let refused = [
        (mfc0(T0, 9), Reason::Cp0Read),
        (mtc0(T0, 12), Reason::Cp0Write),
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
        (lh(T0, A0, 0), Reason::ExceptionAddress),
        (sd(T0, A0, 1), Reason::ExceptionAddress),
        (add(T0, T0, T0), Reason::ExceptionArithmetic),
        (addi(T0, T0, 1), Reason::ExceptionArithmetic),
        (div(T0, ZERO), Reason::ExceptionArithmetic),
        (0x7000_0000, Reason::UnknownInsn),
        (mult(A0, T0), Reason::RegsDiffer),
    ];
    for (insn, why) in refused {
        let mut rr = r;
        rr.gpr[A0 as usize] = 3;
        push(
            &format!("{insn:#010x}"),
            looped(insn),
            rr,
            snap(),
            Some(why),
        );
    }
    type Gate = (fn(&mut Snapshot), Reason);
    let gates: [Gate; 7] = [
        (|s| s.kernel = false, Reason::UserMode),
        (|s| s.ie = false, Reason::IeOff),
        (|s| s.im = 0, Reason::MaskZero),
        (|s| s.pending = 0x80, Reason::Pending),
        (|s| s.exl = true, Reason::ExceptionLevel),
        (|s| s.delay_slot = true, Reason::DelaySlot),
        (|s| s.watch = true, Reason::Watch),
    ];
    for (apply, why) in gates {
        let mut s = snap();
        apply(&mut s);
        push(
            &format!("gate {why:?}"),
            flat(&idle_loop(3)),
            regs(),
            s,
            Some(why),
        );
    }
    let mut held = flat(&idle_loop(3));
    held.hold = true;
    push("hold", held, regs(), snap(), Some(Reason::Denied));
    push("idle loop", flat(&idle_loop(10)), regs(), snap(), None);

    // k0 read before written, a counter, a changing store, a branch in a delay slot.
    let k0 = flat(&[lw(T0, A0, 0), beq(T0, K0, -2), nop()]);
    push("k0 read", k0, regs(), snap(), Some(Reason::K0K1));
    let counter = flat(&[addiu(T0, T0, 1), beq(ZERO, ZERO, -2), nop()]);
    push("counter", counter, regs(), snap(), Some(Reason::RegsDiffer));
    let mut change = flat(&[lw(T0, A0, 0), sw(T1, A0, 8), beq(T0, ZERO, -3), nop()]);
    change.put(FLAGS + 8, 5, 4);
    let mut rr = regs();
    rr.gpr[T1 as usize] = 6;
    push(
        "changing store",
        change,
        rr,
        snap(),
        Some(Reason::NotIdempotent),
    );
    let slot = flat(&[beq(ZERO, ZERO, 1), beq(ZERO, ZERO, -3), nop()]);
    push(
        "branch in a slot",
        slot,
        regs(),
        snap(),
        Some(Reason::UnknownInsn),
    );

    // A byte that changes and comes back: fine on the stack, refused anywhere else.
    for (off, want) in [
        (0, None),
        (1020, None),
        (-1024, None),
        (1024, Some(Reason::NotIdempotent)),
    ] {
        let mut f = flat(&[
            lw(T0, A0, 0),
            lw(T1, SP, off),
            sw(T2, SP, off),
            sw(T1, SP, off),
            beq(T0, ZERO, -5),
            nop(),
        ]);
        f.put(STACK + 4, 9, 4);
        let mut rr = regs();
        rr.gpr[T2 as usize] = 7;
        push(
            &format!("save and restore at sp{off:+}"),
            f,
            rr,
            snap(),
            want,
        );
    }

    // Interrupts masked through Status and never unmasked: Status is not back at the anchor.
    push(
        "status left changed",
        flat(&[
            mfc0(T0, 12),
            ori(T0, T0, 1),
            xori(T0, T0, 1),
            mtc0(T0, 12),
            beq(ZERO, ZERO, -5),
            nop(),
        ]),
        regs(),
        snap(),
        Some(Reason::RegsDiffer),
    );

    // A machine that did not fill in Status: a pass that reads it is refused by name.
    push(
        "status not given",
        flat(&[mfc0(T0, 12), mtc0(T0, 12), beq(ZERO, ZERO, -3), nop()]),
        regs(),
        Snapshot {
            status: 0,
            ..snap()
        },
        Some(Reason::StatusMismatch),
    );

    // A pass that rewrites an instruction it then runs, and puts it back: a fetch after a
    // store with no cache operation is not defined, so it is not proved.
    let mut f = flat(&[
        lw(T0, A0, 0),
        lw(T1, A3, 0),
        sw(T2, A3, 0),
        nop(),
        sw(T1, A3, 0),
        beq(T0, ZERO, -6),
        nop(),
    ]);
    f.put(FLAGS, 0, 4);
    let mut rr = regs();
    rr.gpr[A3 as usize] = KSEG0 + CODE + 12;
    rr.gpr[T2 as usize] = addu(T3, ZERO, ZERO) as u64;
    push("store to code", f, rr, snap(), Some(Reason::StoreToCode));
    v.last_mut().unwrap().cfg = Config {
        transient_stores: true,
        ..cfg()
    };

    // What the park must list: the stored word, which the proof read to compare.
    let mut f = flat(&idle_loop(2));
    f.put(STACK + 8, 0x1111, 4);
    v.push(Case {
        name: "stored word listed".into(),
        cfg: cfg(),
        flat: f,
        regs: regs(),
        snap: snap(),
        want: None,
        lists: vec![STACK + 8, FLAGS],
    });
    v
}

/// The names of the cases the proof answers wrongly.
pub fn wrong_answers() -> Vec<String> {
    let mut bad = vec![];
    for c in cases() {
        let got = prove_with(&c.flat, &c.cfg, &c.regs, &c.snap);
        let ok = match (&got, c.want) {
            (Err(r), Some(w)) => *r == w,
            (Ok(p), None) => c
                .lists
                .iter()
                .all(|w| p.inputs().iter().any(|i| i.word == *w && i.mask != 0)),
            _ => false,
        };
        if !ok {
            bad.push(c.name);
        }
    }
    bad
}
