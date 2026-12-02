//! Proof from state: run one pass of the loop on a small interpreter, from the processor's
//! registers at the anchor, against a read-only view of memory. Nothing is written.
//!
//! The pass is a fixed point when it comes back to the anchor with every register it read
//! before writing it unchanged and every byte it stored holding what memory held before.
//! The interpreter is deterministic, so from that state the processor repeats the pass until an
//! input changes: every byte the pass read, instruction words included, is a park input.

use alloc::boxed::Box;
use alloc::vec;
use core::cell::Cell;

use crate::config::Config;
use crate::mutate::{on, Mutant};
use crate::park::{lanes, Input, MAX_INPUTS};
use crate::policy::Policy;
use crate::types::{AccessKind, Reason, Regs, Snapshot};

const SLOTS: usize = 2 * MAX_INPUTS;
/// Most counter words a park may leave changed.
const MAX_COUNTERS: usize = 8;

/// An array of `v` allocated where it will live, never on the stack.
fn boxed<T: Clone + core::fmt::Debug, const N: usize>(v: T) -> Box<[T; N]> {
    vec![v; N].into_boxed_slice().try_into().unwrap()
}

/// Words touched by the pass, in first-touch order, found by hashing the address. It lives
/// in the engine and is reused: `begin` starts a pass without clearing anything.
pub(crate) struct Words {
    /// The park's inputs as they build up: `mask` is the lanes read from memory, `img` their
    /// image.
    inp: Box<[Input; MAX_INPUTS]>,
    /// The lanes the pass stored, and the shadow image of what it stored.
    stored: Box<[u8; MAX_INPUTS]>,
    shadow: Box<[u64; MAX_INPUTS]>,
    /// A store outside the stack window changed a byte of the word (it may have changed back).
    chg: Box<[bool; MAX_INPUTS]>,
    /// Words the last refused pass left changed outside the stack window: counter candidates.
    cand: [u64; MAX_COUNTERS],
    ncand: usize,
    /// Hash slot to index in `inp`; a slot is in use only if its `stamp` is the current epoch.
    at: Box<[u16; SLOTS]>,
    stamp: Box<[u32; SLOTS]>,
    epoch: u32,
    n: usize,
}

impl Words {
    /// The scratch lives on the heap, built in place: a debug build would otherwise copy its
    /// 46 KB through several stack frames, more than a 64 KiB thread stack allows.
    pub(crate) fn new() -> Self {
        Words {
            inp: boxed(Input::default()),
            stored: boxed(0),
            shadow: boxed(0),
            chg: boxed(false),
            cand: [0; MAX_COUNTERS],
            ncand: 0,
            at: boxed(0),
            stamp: boxed(0),
            epoch: 0,
            n: 0,
        }
    }

    /// Test hook: leave the lanes the pass only stored to out of the first `n` inputs.
    fn forget_store_lanes(&mut self, n: usize) {
        for i in 0..n {
            self.inp[i].mask &= !self.stored[i];
        }
    }

    /// The inputs built so far: the first `n` are meaningful after a parking pass.
    pub(crate) fn inputs(&self) -> &[Input] {
        &self.inp[..]
    }

    /// Forget the last pass in constant time, so a pass refused at its first instruction
    /// stays cheap.
    fn begin(&mut self) {
        self.n = 0;
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamp.fill(0);
            self.epoch = 1;
        }
    }

    fn slot(&mut self, w: u64) -> Result<usize, Reason> {
        let mut h = ((w >> 3).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 53) as usize & (SLOTS - 1);
        loop {
            if self.stamp[h] != self.epoch {
                if self.n == MAX_INPUTS {
                    return Err(Reason::OverCapacity);
                }
                self.stamp[h] = self.epoch;
                self.at[h] = self.n as u16;
                self.inp[self.n] = Input {
                    word: w,
                    ..Input::default()
                };
                self.stored[self.n] = 0;
                self.chg[self.n] = false;
                self.n += 1;
                return Ok(self.n - 1);
            }
            if self.inp[self.at[h] as usize].word == w {
                return Ok(self.at[h] as usize);
            }
            h = (h + 1) & (SLOTS - 1);
        }
    }

    /// Bytes `m` of word `w` as the pass sees them: its own stores first, then memory as
    /// first read (later reads of the same byte see the same value).
    fn get<P: Policy>(&mut self, pol: &P, w: u64, m: u8) -> Result<u64, Reason> {
        let i = self.slot(w)?;
        let e = &mut self.inp[i];
        let need = m & !self.stored[i] & !e.mask;
        if need != 0 {
            let img = pol.word(w).ok_or(Reason::Device)?;
            e.img = (e.img & !lanes(need)) | (img & lanes(need));
            e.mask |= need;
        }
        let st = lanes(self.stored[i]);
        Ok(((self.shadow[i] & st) | (e.img & !st)) & lanes(m))
    }

    /// Does word `i` end the pass holding other bytes than memory held before it?
    fn dirty(&self, i: usize) -> bool {
        (self.shadow[i] ^ self.inp[i].img) & lanes(self.stored[i]) != 0
    }

    /// Fetch bytes `m` of `w`: refused if the pass stored other bytes there.
    fn fetch<P: Policy>(&mut self, pol: &P, w: u64, m: u8) -> Result<u64, Reason> {
        let v = self.get(pol, w, m)?;
        let i = self.slot(w)?;
        let hit = (self.shadow[i] ^ self.inp[i].img) & lanes(m & self.stored[i]) != 0;
        if hit && !on(Mutant::Allow(Reason::StoreToCode)) {
            return Err(Reason::StoreToCode);
        }
        Ok(v)
    }

    fn mark_changed(&mut self, w: u64) -> Result<(), Reason> {
        let i = self.slot(w)?;
        self.chg[i] = true;
        Ok(())
    }

    /// Store bytes `m` of `w`; true if one differs from what memory held before the pass.
    fn put<P: Policy>(&mut self, pol: &P, w: u64, m: u8, val: u64) -> Result<bool, Reason> {
        // The bytes' value before the pass is an input: the closure compares against it.
        self.get(pol, w, m)?;
        let i = self.slot(w)?;
        self.shadow[i] = (self.shadow[i] & !lanes(m)) | (val & lanes(m));
        self.stored[i] |= m;
        Ok((self.inp[i].img ^ val) & lanes(m) != 0)
    }
}

/// Byte lanes and image of an access of `size` at `pa` (no 8-byte crossing); the guest is
/// big-endian, so the first byte in memory is the most significant.
fn lanes_of(pa: u64, size: u8, val: u64) -> (u64, u8, u64) {
    let off = (pa & 7) as u32;
    let (mut m, mut img) = (0u8, 0u64);
    for k in 0..size as u32 {
        m |= 1 << (off + k);
        img |= ((val >> (8 * (size as u32 - 1 - k))) & 0xff) << (8 * (off + k));
    }
    (pa & !7, m, img)
}

fn from_lanes(pa: u64, size: u8, img: u64) -> u64 {
    let off = (pa & 7) as u32;
    (0..size as u32).fold(0, |v, k| (v << 8) | ((img >> (8 * (off + k))) & 0xff))
}

fn sx32(v: u64) -> u64 {
    v as u32 as i32 as i64 as u64
}

const K0: usize = 26;
const K1: usize = 27;
const SP: usize = 29;

struct Cpu<'a, P: Policy> {
    pol: &'a P,
    r: [u64; 32],
    hi: u64,
    lo: u64,
    m: &'a mut Words,
    /// Registers the pass wrote, to refuse k0 and k1 read before written.
    written: u32,
    /// Registers read before the pass wrote them: with the inputs, all the pass depends on.
    read_first: Cell<u32>,
    /// sp at the anchor and the window around it where a store may change a byte and restore it.
    sp: u64,
    window: u64,
    /// Status as the pass has it, and as the anchor had it: the pass may toggle IE only.
    status: u32,
    status0: u32,
    /// Whether `status` agrees with the snapshot's own fields, so a pass may read it.
    status_ok: bool,
    /// The address and size of the open LL, if one is.
    link: Option<(u64, u8)>,
    /// A store may change a byte outside the stack window (restored by the end of the pass).
    changes_ok: bool,
    /// The counter words: a load from one is tainted, a store to one must be.
    ctr: [u64; MAX_COUNTERS],
    nctr: usize,
    /// Registers (and HI, LO) holding something derived from a counter word.
    taint: u32,
    hi_t: bool,
    lo_t: bool,
    /// An operand of the instruction running is tainted, or it loaded from a counter.
    acc: Cell<bool>,
}

impl<P: Policy> Cpu<'_, P> {
    fn reg(&self, i: usize) -> Result<u64, Reason> {
        if self.taint & (1 << i) != 0 {
            self.acc.set(true);
        }
        if self.written & (1 << i) == 0 {
            if (i == K0 || i == K1) && !on(Mutant::Allow(Reason::K0K1)) {
                return Err(Reason::K0K1);
            }
            self.read_first.set(self.read_first.get() | (1 << i));
        }
        Ok(self.r[i])
    }

    /// The result takes the taint of what the instruction read.
    fn set(&mut self, i: usize, v: u64) {
        if i != 0 {
            self.r[i] = v;
            self.written |= 1 << i;
            if self.acc.get() {
                self.taint |= 1 << i;
            } else {
                self.taint &= !(1 << i);
            }
        }
    }

    /// A counter-derived value may not decide anything but the counter's own next value.
    fn sink(&self) -> Result<(), Reason> {
        if self.acc.get() && !on(Mutant::Allow(Reason::CounterFlow)) {
            return Err(Reason::CounterFlow);
        }
        Ok(())
    }

    fn is_counter(&self, w: u64) -> bool {
        self.ctr[..self.nctr].contains(&w)
    }

    /// The machine's translation, refused if it moves the access off its natural alignment:
    /// the lane arithmetic below needs `pa` to share `va`'s offset.
    fn translate(&self, va: u64, size: u8, kind: AccessKind) -> Result<u64, Reason> {
        let pa = self.pol.translate(va, kind)?;
        if pa & (size as u64 - 1) != 0 {
            return Err(Reason::Device);
        }
        Ok(pa)
    }

    fn fetch(&mut self, pc: u64) -> Result<u32, Reason> {
        if pc & 3 != 0 {
            return Err(Reason::ExceptionAddress);
        }
        let pa = self.translate(pc, 4, AccessKind::Fetch)?;
        let (w, m, _) = lanes_of(pa, 4, 0);
        // A counter word differs in the next pass, so code fetched from it would too.
        if self.is_counter(w) && !on(Mutant::Allow(Reason::StoreToCode)) {
            return Err(Reason::StoreToCode);
        }
        let img = self.m.fetch(self.pol, w, m)?;
        Ok(from_lanes(pa, 4, img) as u32)
    }

    fn load(&mut self, va: u64, size: u8) -> Result<u64, Reason> {
        if va & (size as u64 - 1) != 0 {
            return Err(Reason::ExceptionAddress);
        }
        let pa = self.translate(va, size, AccessKind::Load)?;
        let (w, m, _) = lanes_of(pa, size, 0);
        if self.is_counter(w) {
            self.acc.set(true);
        }
        Ok(from_lanes(pa, size, self.m.get(self.pol, w, m)?))
    }

    fn store(&mut self, va: u64, size: u8, val: u64, tainted: bool) -> Result<(), Reason> {
        if va & (size as u64 - 1) != 0 {
            return Err(Reason::ExceptionAddress);
        }
        let pa = self.translate(va, size, AccessKind::Store)?;
        let val = if size == 8 {
            val
        } else {
            val & ((1u64 << (8 * size)) - 1)
        };
        let (w, m, img) = lanes_of(pa, size, val);
        // A tainted value goes only to a counter, and a counter takes only a tainted one.
        if tainted != self.is_counter(w) && (tainted || self.nctr > 0) {
            return Err(if tainted {
                Reason::CounterFlow
            } else {
                Reason::NotIdempotent
            });
        }
        // A byte may change and come back on this processor's own stack, or anywhere if the
        // caller allows it; the end of the pass then judges what stayed changed.
        let changed = self.m.put(self.pol, w, m, img)?;
        if changed && !self.in_window(va, size) {
            if !self.changes_ok && !on(Mutant::SkipStackWindow) {
                return Err(Reason::NotIdempotent);
            }
            self.m.mark_changed(w)?;
        }
        Ok(())
    }

    fn in_window(&self, va: u64, size: u8) -> bool {
        let lo = self.sp.wrapping_sub(self.window);
        let inside = |a: u64| a.wrapping_sub(lo) < self.window.saturating_mul(2);
        inside(va) && inside(va.wrapping_add(size as u64 - 1))
    }

    /// An instruction that can trap or choose what it writes on some value may not take one
    /// derived from a counter: the pass would differ for another counter value.
    fn trap_check(&self, w: u32) -> Result<(), Reason> {
        if self.taint == 0 || on(Mutant::Allow(Reason::CounterFlow)) {
            return Ok(());
        }
        let (rs, rt) = (((w >> 21) & 31) as usize, ((w >> 16) & 31) as usize);
        let t = |i: usize| self.taint & (1 << i) != 0;
        let bad = match w >> 26 {
            8 | 24 => t(rs),
            0 => on_values(w & 63) && (t(rs) || t(rt)),
            _ => false,
        };
        if bad {
            return Err(Reason::CounterFlow);
        }
        Ok(())
    }

    /// One instruction at `pc`. Returns the branch target when it is a taken branch or
    /// jump, `Some(npc + 4)` when a likely branch annuls its slot, and whether it branched.
    fn step(&mut self, pc: u64, w: u32) -> Result<Flow, Reason> {
        use Reason::*;
        self.acc.set(false);
        self.trap_check(w)?;
        let op = w >> 26;
        let (rs, rt, rd) = (
            ((w >> 21) & 31) as usize,
            ((w >> 16) & 31) as usize,
            ((w >> 11) & 31) as usize,
        );
        let sa = (w >> 6) & 31;
        let imm = (w & 0xffff) as i16 as i64 as u64;
        let immu = (w & 0xffff) as u64;
        let bt = pc.wrapping_add(4).wrapping_add(imm << 2);
        let br = |taken: bool, likely: bool| -> Flow {
            if taken {
                Flow::Jump(bt)
            } else if likely {
                Flow::Annul
            } else {
                Flow::Branch
            }
        };
        match op {
            0 => {
                let (x, y) = (self.reg(rs)?, self.reg(rt)?);
                match w & 63 {
                    0 => self.set(rd, sx32(((y as u32) << sa) as u64)),
                    2 => self.set(rd, sx32(((y as u32) >> sa) as u64)),
                    3 => self.set(rd, sx32((((y as u32) as i32) >> sa) as u64)),
                    4 => self.set(rd, sx32(((y as u32) << (x & 31)) as u64)),
                    6 => self.set(rd, sx32(((y as u32) >> (x & 31)) as u64)),
                    7 => self.set(rd, sx32((((y as u32) as i32) >> (x & 31)) as u64)),
                    8 => {
                        self.sink()?;
                        return Ok(Flow::Jump(x));
                    }
                    9 => {
                        self.sink()?;
                        if rd == rs {
                            return refuse(UnknownInsn);
                        }
                        self.set(rd, pc.wrapping_add(8));
                        return Ok(Flow::Jump(x));
                    }
                    10 => {
                        if y == 0 {
                            self.set(rd, x)
                        }
                    }
                    11 => {
                        if y != 0 {
                            self.set(rd, x)
                        }
                    }
                    12 | 13 => return refuse(Trap),
                    15 => {}
                    16 => {
                        self.acc.set(self.acc.get() || self.hi_t);
                        self.set(rd, self.hi)
                    }
                    17 => (self.hi, self.hi_t) = (x, self.acc.get()),
                    18 => {
                        self.acc.set(self.acc.get() || self.lo_t);
                        self.set(rd, self.lo)
                    }
                    19 => (self.lo, self.lo_t) = (x, self.acc.get()),
                    20 => self.set(rd, y << (x & 63)),
                    22 => self.set(rd, y >> (x & 63)),
                    23 => self.set(rd, ((y as i64) >> (x & 63)) as u64),
                    24 => {
                        let p = (x as u32 as i32 as i64) * (y as u32 as i32 as i64);
                        (self.lo, self.hi) = (sx32(p as u64), sx32((p >> 32) as u64));
                        (self.lo_t, self.hi_t) = (self.acc.get(), self.acc.get());
                    }
                    25 => {
                        let p = (x as u32 as u64) * (y as u32 as u64);
                        (self.lo, self.hi) = (sx32(p), sx32(p >> 32));
                        (self.lo_t, self.hi_t) = (self.acc.get(), self.acc.get());
                    }
                    26 | 27 | 30 | 31 => {
                        // Divide by zero and overflow are unpredictable: refuse.
                        let r = match w & 63 {
                            26 => {
                                let (n, d) = (x as u32 as i32, y as u32 as i32);
                                n.checked_div(d)
                                    .zip(n.checked_rem(d))
                                    .map(|(q, m)| (sx32(q as u32 as u64), sx32(m as u32 as u64)))
                            }
                            27 => {
                                let (n, d) = (x as u32, y as u32);
                                n.checked_div(d)
                                    .zip(n.checked_rem(d))
                                    .map(|(q, m)| (sx32(q as u64), sx32(m as u64)))
                            }
                            30 => {
                                let (n, d) = (x as i64, y as i64);
                                n.checked_div(d)
                                    .zip(n.checked_rem(d))
                                    .map(|(q, m)| (q as u64, m as u64))
                            }
                            _ => x.checked_div(y).zip(x.checked_rem(y)),
                        };
                        let Some((q, m)) = r else {
                            return refuse(ExceptionArithmetic);
                        };
                        (self.lo, self.hi) = (q, m);
                        (self.lo_t, self.hi_t) = (self.acc.get(), self.acc.get());
                    }
                    28 => {
                        let p = (x as i64 as i128) * (y as i64 as i128);
                        (self.lo, self.hi) = (p as u64, (p >> 64) as u64);
                        (self.lo_t, self.hi_t) = (self.acc.get(), self.acc.get());
                    }
                    29 => {
                        let p = (x as u128) * (y as u128);
                        (self.lo, self.hi) = (p as u64, (p >> 64) as u64);
                        (self.lo_t, self.hi_t) = (self.acc.get(), self.acc.get());
                    }
                    32 => match (x as u32 as i32).checked_add(y as u32 as i32) {
                        Some(s) => self.set(rd, s as i64 as u64),
                        None => return refuse(ExceptionArithmetic),
                    },
                    33 => self.set(rd, sx32(x.wrapping_add(y))),
                    34 => match (x as u32 as i32).checked_sub(y as u32 as i32) {
                        Some(s) => self.set(rd, s as i64 as u64),
                        None => return refuse(ExceptionArithmetic),
                    },
                    35 => self.set(rd, sx32(x.wrapping_sub(y))),
                    36 => self.set(rd, x & y),
                    37 => self.set(rd, x | y),
                    38 => self.set(rd, x ^ y),
                    39 => self.set(rd, !(x | y)),
                    42 => self.set(rd, ((x as i64) < (y as i64)) as u64),
                    43 => self.set(rd, (x < y) as u64),
                    44 => match (x as i64).checked_add(y as i64) {
                        Some(s) => self.set(rd, s as u64),
                        None => return refuse(ExceptionArithmetic),
                    },
                    45 => self.set(rd, x.wrapping_add(y)),
                    46 => match (x as i64).checked_sub(y as i64) {
                        Some(s) => self.set(rd, s as u64),
                        None => return refuse(ExceptionArithmetic),
                    },
                    47 => self.set(rd, x.wrapping_sub(y)),
                    f @ (48..=52 | 54) => {
                        let taken = match f {
                            48 => (x as i64) >= (y as i64),
                            49 => x >= y,
                            50 => (x as i64) < (y as i64),
                            51 => x < y,
                            52 => x == y,
                            _ => x != y,
                        };
                        if taken {
                            return refuse(Trap);
                        }
                    }
                    56 => self.set(rd, y << sa),
                    58 => self.set(rd, y >> sa),
                    59 => self.set(rd, ((y as i64) >> sa) as u64),
                    60 => self.set(rd, y << (sa + 32)),
                    62 => self.set(rd, y >> (sa + 32)),
                    63 => self.set(rd, ((y as i64) >> (sa + 32)) as u64),
                    _ => return refuse(UnknownInsn),
                }
            }
            1 => {
                let x = self.reg(rs)? as i64;
                self.sink()?;
                match rt {
                    0..=3 => return Ok(br(if rt & 1 == 0 { x < 0 } else { x >= 0 }, rt >= 2)),
                    16..=19 => {
                        if rs == 31 {
                            return refuse(UnknownInsn);
                        }
                        self.set(31, pc.wrapping_add(8));
                        return Ok(br(if rt & 1 == 0 { x < 0 } else { x >= 0 }, rt >= 18));
                    }
                    8..=12 | 14 => {
                        let (x, i) = (x, imm as i64);
                        let taken = match rt {
                            8 => x >= i,
                            9 => (x as u64) >= imm,
                            10 => x < i,
                            11 => (x as u64) < imm,
                            12 => x == i,
                            _ => x != i,
                        };
                        if taken {
                            return refuse(Trap);
                        }
                    }
                    _ => return refuse(UnknownInsn),
                }
            }
            2 | 3 => {
                if op == 3 {
                    self.set(31, pc.wrapping_add(8));
                }
                let t = (pc.wrapping_add(4) & !0x0fff_ffff) | ((w as u64 & 0x03ff_ffff) << 2);
                return Ok(Flow::Jump(t));
            }
            4 | 5 | 20 | 21 => {
                let eq = self.reg(rs)? == self.reg(rt)?;
                self.sink()?;
                return Ok(br(if op & 1 == 0 { eq } else { !eq }, op >= 20));
            }
            6 | 7 | 22 | 23 => {
                let x = self.reg(rs)? as i64;
                self.sink()?;
                return Ok(br(if op & 1 == 0 { x <= 0 } else { x > 0 }, op >= 22));
            }
            8 => match (self.reg(rs)? as u32 as i32).checked_add(imm as i32) {
                Some(s) => self.set(rt, s as i64 as u64),
                None => return refuse(ExceptionArithmetic),
            },
            9 => self.set(rt, sx32(self.reg(rs)?.wrapping_add(imm))),
            10 => self.set(rt, ((self.reg(rs)? as i64) < (imm as i64)) as u64),
            11 => self.set(rt, (self.reg(rs)? < imm) as u64),
            12 => self.set(rt, self.reg(rs)? & immu),
            13 => self.set(rt, self.reg(rs)? | immu),
            14 => self.set(rt, self.reg(rs)? ^ immu),
            15 => self.set(rt, sx32(immu << 16)),
            24 => match (self.reg(rs)? as i64).checked_add(imm as i64) {
                Some(s) => self.set(rt, s as u64),
                None => return refuse(ExceptionArithmetic),
            },
            25 => self.set(rt, self.reg(rs)?.wrapping_add(imm)),
            32 | 33 | 35 | 36 | 37 | 39 | 55 => {
                let size = match op {
                    32 | 36 => 1,
                    33 | 37 => 2,
                    35 | 39 => 4,
                    _ => 8,
                };
                let a = self.reg(rs)?.wrapping_add(imm);
                self.sink()?;
                self.link = None;
                let v = self.load(a, size)?;
                let v = match op {
                    32 => v as u8 as i8 as i64 as u64,
                    33 => v as u16 as i16 as i64 as u64,
                    35 => sx32(v),
                    _ => v,
                };
                self.set(rt, v);
            }
            40 | 41 | 43 | 63 => {
                let size = match op {
                    40 => 1,
                    41 => 2,
                    43 => 4,
                    _ => 8,
                };
                let a = self.reg(rs)?.wrapping_add(imm);
                self.sink()?;
                self.link = None;
                let d = self.reg(rt)?;
                self.store(a, size, d, self.acc.get())?;
            }
            // LL and LLD: the link stays open until the SC, which the pass must reach.
            48 | 52 => {
                let size = if op == 48 { 4 } else { 8 };
                let a = self.reg(rs)?.wrapping_add(imm);
                self.sink()?;
                if self.link.is_some() && !on(Mutant::Allow(LoadLinked)) {
                    return Err(LoadLinked);
                }
                self.link = None;
                let v = self.load(a, size)?;
                self.link = Some((a, size));
                self.set(rt, if op == 48 { sx32(v) } else { v });
            }
            // SC and SCD, taken to succeed: the same processor's link, no other access since,
            // and a failure only repeats the sequence.
            56 | 60 => {
                let size = if op == 56 { 4 } else { 8 };
                let a = self.reg(rs)?.wrapping_add(imm);
                self.sink()?;
                if self.link != Some((a, size)) {
                    return refuse(StoreConditional);
                }
                self.link = None;
                let d = self.reg(rt)?;
                self.store(a, size, d, self.acc.get())?;
                self.acc.set(false);
                self.set(rt, 1);
            }
            51 => {}
            // Status is the one CP0 register a pass may use: read it, and write it back with
            // IE toggled and every other bit as at the anchor.
            16 if rd == 12 && w & 0x7ff == 0 && (rs == 0 || rs == 4) => {
                if rs == 0 {
                    if !self.status_ok {
                        return refuse(StatusMismatch);
                    }
                    self.set(rt, sx32(self.status as u64));
                } else {
                    if !self.status_ok {
                        return refuse(StatusMismatch);
                    }
                    let v = self.reg(rt)?;
                    self.sink()?;
                    if (v as u32 ^ self.status0) & !1 != 0 && !on(Mutant::Allow(Cp0Write)) {
                        return Err(Cp0Write);
                    }
                    self.status = v as u32;
                }
            }
            16 => {
                return refuse(match rs {
                    0 | 1 => Cp0Read,
                    4 | 5 => Cp0Write,
                    _ => match w & 63 {
                        1 | 2 | 6 | 8 => Tlb,
                        24 => Eret,
                        32 => Wait,
                        _ => UnknownInsn,
                    },
                })
            }
            17..=19 | 49 | 50 | 53 | 54 | 57 | 58 | 61 | 62 => return refuse(Fp),
            26 | 27 | 34 | 38 | 42 | 44 | 45 | 46 => return refuse(Unaligned),
            47 => return refuse(CacheInstruction),
            _ => return refuse(UnknownInsn),
        }
        Ok(Flow::Next)
    }
}

/// SPECIAL functions that trap on some operand values (add, sub, divide, the compare-and-trap
/// group) or write their result only on one (`MOVZ`, `MOVN`).
fn on_values(f: u32) -> bool {
    let moves_or_divides = matches!(f, 10 | 11 | 26 | 27 | 30 | 31);
    let overflows_or_compares = matches!(f, 32 | 34 | 44 | 46 | 48..=52 | 54);
    moves_or_divides || overflows_or_compares
}

fn refuse(r: Reason) -> Result<Flow, Reason> {
    if on(Mutant::Allow(r)) {
        return Ok(Flow::Next);
    }
    Err(r)
}

enum Flow {
    Next,
    /// A branch not taken: the slot runs, then the next instruction.
    Branch,
    /// A likely branch not taken: the slot is skipped.
    Annul,
    Jump(u64),
}

/// The state the machine reports must be one where a wait for an interrupt is possible.
/// The machine is asked last, and only about a state that passed the rest.
fn gate<P: Policy>(pol: &P, s: &Snapshot) -> Result<(), Reason> {
    let refusals = [
        (!s.kernel, Reason::UserMode),
        (!s.ie, Reason::IeOff),
        (s.im == 0, Reason::MaskZero),
        (s.pending & s.im != 0, Reason::Pending),
        (s.exl || s.erl, Reason::ExceptionLevel),
        (s.delay_slot, Reason::DelaySlot),
        (s.watch, Reason::Watch),
    ];
    match refusals
        .into_iter()
        .find(|&(no, why)| no && !on(Mutant::Allow(why)))
    {
        Some((_, why)) => Err(why),
        None if !pol.allow_park(s) && !on(Mutant::Allow(Reason::Denied)) => Err(Reason::Denied),
        None => Ok(()),
    }
}

/// Prove the loop at `s.pc` from the state the processor has there: one pass that comes
/// back to the anchor with the same live registers and every store idempotent. On success
/// the park's inputs are the first `n` entries of `words`, `n` being the result.
pub(crate) fn prove_from_state<P: Policy>(
    pol: &P,
    cfg: &Config,
    regs: &Regs,
    s: &Snapshot,
    words: &mut Words,
) -> Result<usize, Reason> {
    gate(pol, s)?;
    words.ncand = 0;
    let first = run(pol, cfg, regs, s, words, &[]);
    // The first pass found words it left changed outside the stack window: run it again
    // knowing them as counters, which the pass must not depend on.
    if first == Err(Reason::NotIdempotent) && cfg.counters && words.ncand > 0 {
        let ctr = words.cand;
        let n = words.ncand;
        return run(pol, cfg, regs, s, words, &ctr[..n]);
    }
    first
}

fn run<P: Policy>(
    pol: &P,
    cfg: &Config,
    regs: &Regs,
    s: &Snapshot,
    words: &mut Words,
    ctr: &[u64],
) -> Result<usize, Reason> {
    let anchor = s.pc;
    words.begin();
    let mut r = regs.gpr;
    // Register zero reads as zero whatever the caller put there.
    r[0] = 0;
    let mut c = Cpu {
        pol,
        r,
        hi: regs.hi,
        lo: regs.lo,
        m: words,
        written: 1,
        read_first: Cell::new(0),
        sp: regs.gpr[SP],
        window: cfg.stack_window,
        status: s.status,
        status0: s.status,
        // Kernel mode with EXL and ERL clear is KSU 0 and both bits 0.
        status_ok: s.status & 1 == s.ie as u32
            && (s.status >> 8) as u8 == s.im
            && s.status & 0x1e == 0,
        link: None,
        changes_ok: cfg.transient_stores || cfg.counters,
        ctr: [0; MAX_COUNTERS],
        nctr: ctr.len(),
        taint: 0,
        hi_t: false,
        lo_t: false,
        acc: Cell::new(false),
    };
    c.ctr[..ctr.len()].copy_from_slice(ctr);
    let (mut pc, mut slot): (u64, Option<u64>) = (anchor, None);
    for _ in 0..cfg.max_insns {
        let w = c.fetch(pc)?;
        let next = match (slot, c.step(pc, w)?) {
            (Some(_), Flow::Jump(_) | Flow::Branch | Flow::Annul) => {
                return Err(Reason::UnknownInsn)
            }
            (Some(t), Flow::Next) => {
                slot = None;
                t
            }
            (None, Flow::Next) => pc.wrapping_add(4),
            (None, Flow::Branch) => {
                slot = Some(pc.wrapping_add(8));
                pc.wrapping_add(4)
            }
            (None, Flow::Jump(t)) => {
                slot = Some(t);
                pc.wrapping_add(4)
            }
            (None, Flow::Annul) => pc.wrapping_add(8),
        };
        pc = next;
        if pc == anchor && slot.is_none() {
            let n = close(&mut c, regs, cfg)?;
            if on(Mutant::SkipStoreInputs) {
                c.m.forget_store_lanes(n);
            }
            return Ok(n);
        }
    }
    Err(Reason::NoRepeat)
}

/// The pass is back at the anchor: judge the state it came back in.
fn close<P: Policy>(c: &mut Cpu<'_, P>, regs: &Regs, cfg: &Config) -> Result<usize, Reason> {
    if c.link.is_some() && !on(Mutant::Allow(Reason::LoadLinked)) {
        return Err(Reason::LoadLinked);
    }
    if !words_settled(c, cfg) && !on(Mutant::SkipCleanCheck) {
        return Err(Reason::NotIdempotent);
    }
    // Only registers the pass read before writing them decide its future.
    let live = c.read_first.get();
    let same = (1..32).all(|i| live & (1 << i) == 0 || c.r[i] == regs.gpr[i]);
    if !same && !on(Mutant::SkipRegsCheck) {
        return Err(Reason::RegsDiffer);
    }
    if (c.hi != regs.hi || c.lo != regs.lo) && !on(Mutant::SkipHiLoCheck) {
        return Err(Reason::RegsDiffer);
    }
    if c.status != c.status0 && !on(Mutant::SkipStatusCheck) {
        return Err(Reason::RegsDiffer);
    }
    // A register or HI or LO the next pass reads first may not hold a counter's value.
    if (c.taint & live != 0 || c.hi_t || c.lo_t) && !on(Mutant::Allow(Reason::CounterFlow)) {
        return Err(Reason::CounterFlow);
    }
    Ok(c.m.n)
}

/// Every stored byte holds what memory held before the pass, except counters the pass was run
/// knowing. A first pass that leaves other words changed records them as candidates.
fn words_settled<P: Policy>(c: &mut Cpu<'_, P>, cfg: &Config) -> bool {
    let (mut ok, mut ncand) = (true, 0);
    let m = &mut *c.m;
    let mut cand = [0u64; MAX_COUNTERS];
    for i in 0..m.n {
        let dirty = m.dirty(i);
        if dirty && !m.chg[i] {
            ok = false;
        } else if dirty && c.ctr[..c.nctr].contains(&m.inp[i].word) {
            // A counter the pass was proved not to depend on.
        } else if dirty {
            ok = false;
            if ncand < MAX_COUNTERS {
                cand[ncand] = m.inp[i].word;
            }
            ncand += 1;
        } else if m.chg[i]
            && !cfg.transient_stores
            && !c.ctr[..c.nctr].contains(&m.inp[i].word)
            && !on(Mutant::SkipStackWindow)
        {
            // Changed and restored outside the stack window, which the caller did not allow.
            ok = false;
            ncand = MAX_COUNTERS + 1;
        }
    }
    let found = ncand <= MAX_COUNTERS && c.nctr == 0;
    m.ncand = if found { ncand } else { 0 };
    m.cand = cand;
    ok
}

#[cfg(test)]
mod tests {
    use super::Words;

    #[test]
    fn the_epoch_counter_wraps_without_reviving_old_slots() {
        let mut w = Words::new();
        w.begin();
        w.slot(8).unwrap();
        assert_eq!(w.n, 1);
        w.epoch = u32::MAX;
        w.begin();
        assert_eq!(w.n, 0);
        w.slot(8).unwrap();
        assert_eq!(w.n, 1, "a slot from before the wrap came back to life");
    }
}
