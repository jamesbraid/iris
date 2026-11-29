//! Shared test kit: assembler, a flat memory the proof reads, and the synthetic loops.
#![allow(dead_code)]

pub mod asm;
pub mod fuzz;
pub mod oracle;
pub mod sim;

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

/// What a park waits on, copied out of the engine's outcome.
#[derive(Debug)]
pub struct Park(pub Vec<Input>);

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
    match Engine::new(*cfg).prove(f, r, s) {
        Outcome::Park(i) => Ok(Park(i.to_vec())),
        Outcome::Retry(why) | Outcome::Stop(why) => Err(why),
    }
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
