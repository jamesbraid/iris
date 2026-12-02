//! Seeded random loops against the simulator.
//!
//! A case is a random loop on the simulator in a random start state. Every park the proof
//! makes is replayed by the oracle in `oracle`, which knows nothing of the proof.
#![allow(dead_code)]

use super::asm::*;
use super::oracle::{check, Rules, SimPolicy};
use super::prove_with;
use super::sim::{Machine, KSEG0, KSEG1};
use super::{CODE, FLAGS, STACK};
use idle_detect::{test_hooks as mutate, Config};
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    pub fn pick<T: Copy>(&mut self, v: &[T]) -> T {
        v[self.below(v.len() as u64) as usize]
    }
    pub fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
}

const TEMPS: [u32; 4] = [T0, T1, T2, T3];
const BASES: [u32; 5] = [A0, A0, SP, A1, A3];
const SUB: u64 = CODE + 0x800;

/// A slot of `size` within 128 bytes of a base: a few lines, some shared by several ops.
/// One in twenty is a byte off its alignment: the proof must refuse it.
fn off(r: &mut Rng, size: i32) -> i32 {
    let o = r.below(16) as i32 * size % 128;
    if size > 1 && r.chance(5) {
        o + 1
    } else {
        o
    }
}

fn reg(r: &mut Rng) -> u32 {
    if r.chance(10) {
        r.pick(&[K0, K1, S0, S1])
    } else {
        r.pick(&TEMPS)
    }
}

/// One random instruction, or a short sequence.
fn decoration(r: &mut Rng, out: &mut Vec<u32>) {
    let base = r.pick(&BASES);
    match r.below(72) {
        0..=5 => out.push(lw(reg(r), base, off(r, 4))),
        6 => out.push(lbu(reg(r), base, off(r, 1))),
        7 => out.push(ld(reg(r), base, off(r, 8))),
        8 => out.push(match r.below(3) {
            0 => lb(reg(r), base, off(r, 1)),
            1 => lh(reg(r), base, off(r, 2)),
            _ => lhu(reg(r), base, off(r, 2)),
        }),
        9..=12 => out.push(sw(reg(r), base, off(r, 4))),
        13 => out.push(if r.chance(60) {
            sb(reg(r), base, off(r, 1))
        } else {
            sh(reg(r), base, off(r, 2))
        }),
        14 => out.push(sd(reg(r), base, off(r, 8))),
        15..=20 => {
            let (a, b, c) = (reg(r), reg(r), reg(r));
            out.push(r.pick(&[
                addu(a, b, c),
                subu(a, b, c),
                or(a, b, c),
                xor(a, b, c),
                and(a, b, c),
                slt(a, b, c),
            ]))
        }
        21..=24 => {
            let (a, b) = (reg(r), reg(r));
            out.push(addiu(a, b, r.pick(&[-1, 1, 4, 8])))
        }
        25 => {
            let (a, b) = (reg(r), reg(r));
            out.push(r.pick(&[sll(a, b, 2), dsll(a, b, 3), dsrl(a, b, 1)]))
        }
        26 => {
            let (a, b, c) = (reg(r), reg(r), reg(r));
            out.push(if r.chance(50) {
                movz(a, b, c)
            } else {
                movn(a, b, c)
            })
        }
        27 => {
            let (a, b) = (reg(r), reg(r));
            out.push(ori(a, b, r.pick(&[0, 1, 0xff])))
        }
        28 => {
            let a = reg(r);
            out.push(mfc0(a, r.pick(&[9, 1, 12, 13, 8, 15])))
        }
        29 => {
            let rt = reg(r);
            out.push(mtc0(rt, r.pick(&[12, 12, 12, 4, 11])))
        }
        30 => {
            // Read Status, write it back unchanged.
            let t = reg(r);
            out.push(mfc0(t, 12));
            out.push(mtc0(t, 12));
        }
        31 => out.push(ll(reg(r), base, off(r, 4))),
        32 => out.push(sc(reg(r), base, off(r, 4))),
        33 => out.push(lld(reg(r), base, off(r, 8))),
        34 => {
            let a = reg(r);
            out.push(r.pick(&[
                cache(0, base, 0),
                tlbp(),
                wait(),
                lwc1(0, base, 0),
                lwl(a, base, 0),
            ]))
        }
        35 => out.push(sync()),
        36 => out.push(pref(base, 0)),
        37 | 38 => {
            let a = reg(r);
            out.push(lw(a, A2, r.pick(&[0, 8, 16])))
        }
        39 => {
            let a = reg(r);
            out.push(sw(a, A2, 0))
        }
        40 => {
            out.push(jal(((KSEG0 + SUB) >> 2) as u32));
            out.push(nop());
        }
        41 => {
            // Skip the next instruction when a register is zero.
            out.push(beq(reg(r), ZERO, 2));
            out.push(nop());
            // One word to skip; a two-word decoration (a call) would leave a branch in a
            // delay slot, which the architecture leaves undefined.
            let mut one = vec![];
            decoration(r, &mut one);
            out.push(if one.len() == 1 { one[0] } else { nop() });
        }
        42 => out.push(r.pick(&[syscall(), brk()])),
        43 => {
            let a = reg(r);
            out.push(lui(a, 0x1000))
        }
        44 => {
            let (a, b) = (reg(r), reg(r));
            out.push(sltiu(a, b, 3))
        }
        45 => {
            let a = reg(r);
            out.push(r.pick(&[eret(), mtc0(a, 9), mtc0(a, 13)]))
        }
        48 | 49 => {
            // A counter kept in memory: the register is scrubbed, the word is not.
            let (t, o) = (reg(r), off(r, 4));
            out.push(lw(t, base, o));
            out.push(addiu(t, t, 1));
            out.push(sw(t, base, o));
        }
        50 | 51 => {
            // Swap two words: the state alternates, so it repeats every second pass.
            let (a, b) = (reg(r), reg(r));
            out.push(lw(a, base, 0));
            out.push(lw(b, base, 8));
            out.push(sw(a, base, 8));
            out.push(sw(b, base, 0));
        }
        54 | 55 => {
            // A flag flipped in memory each pass.
            let (t, o) = (reg(r), off(r, 4));
            out.push(lw(t, base, o));
            out.push(xori(t, t, 1));
            out.push(sw(t, base, o));
        }
        56 | 57 => {
            // Save a word, overwrite it, put it back.
            let (a, b) = (reg(r), reg(r));
            out.push(lw(a, base, 8));
            out.push(sw(b, base, 8));
            out.push(sw(a, base, 8));
        }
        58 | 59 => {
            // An atomic add on a word: the word changes each pass.
            let (t, o) = (reg(r), off(r, 4));
            out.push(ll(t, base, o));
            out.push(addiu(t, t, r.pick(&[1, 5, 8])));
            out.push(sc(t, base, o));
        }
        60 | 61 => {
            // A lock taken and released: the word changes and comes back. Or not, when it
            // starts held or the store is not a release.
            let (a, b, o) = (reg(r), reg(r), off(r, 4));
            out.push(ll(a, base, o));
            out.push(ori(b, ZERO, 1));
            out.push(sc(b, base, o));
            out.push(sync());
            out.push(if r.chance(90) {
                sw(ZERO, base, o)
            } else {
                sw(S0, base, o)
            });
        }
        62 | 63 => {
            // Interrupts off and back on: Status read, IE cleared, written, then restored.
            let (t, u) = (reg(r), reg(r));
            out.push(mfc0(t, 12));
            out.push(ori(u, t, 1));
            out.push(xori(u, u, 1));
            out.push(mtc0(u, 12));
            out.push(if r.chance(90) {
                mtc0(t, 12)
            } else {
                mtc0(u, 12)
            });
        }
        64 => {
            // A counter that decides something: the branch makes the pass depend on it.
            let (t, o) = (reg(r), off(r, 4));
            out.push(lw(t, base, o));
            out.push(addiu(t, t, 1));
            out.push(sw(t, base, o));
            out.push(r.pick(&[beq(t, ZERO, 1), bgtz(t, 1), bltz(t, 1)]));
            out.push(nop());
        }
        65 => {
            // A counter's value copied out: to a flag, or to the stack.
            let (t, o) = (reg(r), off(r, 4));
            out.push(lw(t, base, o));
            out.push(addiu(t, t, 1));
            out.push(sw(t, base, o));
            out.push(sw(t, r.pick(&[A0, SP]), off(r, 4)));
        }
        66 => {
            // An index made from a counter picks the word to load.
            let (t, u) = (reg(r), reg(r));
            out.push(lw(t, base, 0));
            out.push(addiu(t, t, 8));
            out.push(sw(t, base, 0));
            out.push(andi(u, t, 0x78));
            out.push(addu(u, u, A0));
            out.push(lw(reg(r), u, 0));
        }
        67 => {
            // A counter feeds a conditional move or a divide.
            let (t, a, b) = (reg(r), reg(r), reg(r));
            out.push(lw(t, base, 0));
            out.push(addiu(t, t, 1));
            out.push(sw(t, base, 0));
            out.push(r.pick(&[
                movz(a, b, t),
                movn(a, b, t),
                movz(a, t, b),
                div(a, t),
                divu(b, t),
            ]));
        }
        68 | 69 => {
            // A lock word taken by LL/SC and released by a plain store of zero, with the
            // release sometimes left out.
            let (a, b, o) = (reg(r), reg(r), off(r, 4));
            out.push(ll(a, base, o));
            out.push(bne(a, ZERO, 3));
            out.push(ori(b, ZERO, 1));
            out.push(sc(b, base, o));
            if r.chance(70) {
                out.push(sw(ZERO, base, o));
            }
        }
        70 | 71 => {
            // A counter kept in an instruction this pass fetches: its immediate grows by one.
            let back = CODE as i32 - FLAGS as i32 + 4 * out.len() as i32;
            let t = reg(r);
            out.push(addiu(t, ZERO, 0));
            out.push(lw(T3, A0, back));
            out.push(addiu(T3, T3, 1));
            out.push(sw(T3, A0, back));
        }
        53 => {
            // Read a word twice: a foreign store between the reads shows up.
            let (a, b, o) = (reg(r), reg(r), off(r, 4));
            out.push(lw(a, base, o));
            out.push(lw(b, base, o));
        }
        _ => out.push(nop()),
    }
}

pub struct Case {
    pub code: Vec<u32>,
    pub flags: Vec<(u64, u64)>,
    pub status: u64,
    pub stack_noise: bool,
    pub ip: u8,
    pub hold: bool,
}

pub fn make_case(seed: u64) -> Case {
    let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    for _ in 0..4 {
        r.next();
    }
    let mut code = vec![];
    if r.chance(80) {
        // The polls first, then random decoration, then scrub the temporaries so the registers
        // come back and only the refusals decide.
        for _ in 0..r.below(3) {
            code.push(lw(r.pick(&TEMPS[..3]), A0, r.pick(&[0, 8, 16, 24])));
        }
        for _ in 0..1 + r.below(8) {
            decoration(&mut r, &mut code);
        }
        code.push(lw(T3, A0, 0));
        for t in [T0, T1, T2] {
            code.push(addu(t, ZERO, ZERO));
        }
        for t in [K0, K1] {
            if r.chance(50) {
                code.push(addu(t, ZERO, ZERO));
            }
        }
    } else {
        for _ in 0..3 + r.below(8) {
            decoration(&mut r, &mut code);
        }
        code.push(lw(T3, A0, 0));
    }
    let len = code.len() as i32;
    code.extend([beq(T3, ZERO, -(len + 1)), nop(), brk()]);
    let flags = (0..16u64)
        .map(|i| (FLAGS + 8 * i, if r.chance(75) { 0 } else { r.below(3) }))
        .collect();
    let mut status = 0xff01u64;
    if r.chance(15) {
        status = 1 | (r.below(256) << 8);
    }
    match r.below(30) {
        0 => status &= !1,
        1 => status &= !0xff00,
        2 => status |= 2,
        3 => status |= 0x10,
        _ => {}
    }
    let mut c = Case {
        code,
        flags,
        status,
        stack_noise: r.chance(30),
        ip: if r.chance(8) { r.below(256) as u8 } else { 0 },
        hold: r.chance(5),
    };
    // Half the pending lines are masked, which the proof lets through.
    let im = (r.below(256) as u8) & !c.ip;
    if c.ip != 0 && im != 0 && r.chance(50) {
        c.status = (c.status & !0xff00) | (im as u64) << 8;
    }
    c
}

fn template() -> &'static Machine {
    static T: OnceLock<Machine> = OnceLock::new();
    T.get_or_init(Machine::new)
}

pub fn build(c: &Case, seed: u64) -> Machine {
    let mut m = template().clone();
    m.load_code(CODE, &c.code);
    m.load_code(SUB, &[addu(T0, T0, ZERO), jr(RA), nop()]);
    m.pc = KSEG0 + CODE;
    m.gpr[A0 as usize] = KSEG0 + FLAGS;
    m.gpr[A1 as usize] = KSEG0 + FLAGS + 0x1000;
    m.gpr[A2 as usize] = KSEG1 + 0x1f00_0000;
    m.gpr[A3 as usize] = KSEG1 + FLAGS;
    m.gpr[SP as usize] = KSEG0 + STACK;
    m.gpr[S0 as usize] = 0x1111;
    m.gpr[S1 as usize] = 0x2222;
    m.set_status(c.status);
    m.ip = c.ip;
    for &(a, v) in &c.flags {
        m.write_mem(a, v, 8);
    }
    if c.stack_noise {
        let mut r = Rng(seed | 1);
        for k in 0..8 {
            m.write_mem(STACK + 8 * k, r.next(), 8);
        }
    }
    m
}

#[derive(Default, Debug, Clone)]
pub struct Tally {
    pub cases: u64,
    pub parks: u64,
    /// Parks with a line pending and masked.
    pub masked_parks: u64,
    /// Parks under each set of rules: strict, transient, transient and counters, counters.
    pub parks_by_rules: [u64; 4],
    pub unsound: u64,
    pub unsound_why: BTreeMap<&'static str, u64>,
    pub refused: BTreeMap<&'static str, u64>,
    pub first_bad: Option<u64>,
}

/// Run one case; returns whether the proof parked something the oracle calls unsound.
pub fn run_one(seed: u64, t: &mut Tally) -> bool {
    let c = make_case(seed);
    let m = build(&c, seed);
    let pol = SimPolicy {
        m: &m,
        hold: c.hold,
    };
    t.cases += 1;
    let mut bad = false;
    // The same loop under each set of rules the caller may choose.
    for (k, (transient_stores, counters)) in
        [(false, false), (true, false), (true, true), (false, true)]
            .into_iter()
            .enumerate()
    {
        let cfg = Config {
            transient_stores,
            counters,
            ..Config::default()
        };
        match prove_with(&pol, &cfg, &m.regs(), &m.snapshot()) {
            Err(r) => *t.refused.entry(r.name()).or_default() += 1,
            Ok(p) => {
                t.parks += 1;
                t.parks_by_rules[k] += 1;
                let s = m.snapshot();
                t.masked_parks += (s.pending != 0 && s.pending & s.im == 0) as u64;
                let rules = Rules {
                    transient: transient_stores,
                    counters,
                };
                if let Err(why) = check(&m, &p, cfg.stack_window, rules) {
                    t.unsound += 1;
                    *t.unsound_why.entry(why).or_default() += 1;
                    t.first_bad.get_or_insert(seed);
                    bad = true;
                }
            }
        }
    }
    bad
}

pub fn cases() -> u64 {
    std::env::var("FUZZ_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20_000)
}

fn run_range(lo: u64, hi: u64, mutant: Option<mutate::Mutant>) -> Tally {
    #[cfg(feature = "mutate")]
    mutate::set(mutant);
    let _ = mutant;
    let mut t = Tally::default();
    for s in lo..hi {
        run_one(s, &mut t);
    }
    t
}

fn merge(a: &mut Tally, b: Tally) {
    a.cases += b.cases;
    a.parks += b.parks;
    a.masked_parks += b.masked_parks;
    for k in 0..4 {
        a.parks_by_rules[k] += b.parks_by_rules[k];
    }
    a.unsound += b.unsound;
    for (k, v) in b.unsound_why {
        *a.unsound_why.entry(k).or_default() += v;
    }
    for (k, v) in b.refused {
        *a.refused.entry(k).or_default() += v;
    }
    a.first_bad = a.first_bad.or(b.first_bad);
}

/// `n` cases from seed `base` on every core, with `mutant` weakened in each thread.
pub fn run_parallel(n: u64, base: u64, mutant: Option<mutate::Mutant>) -> Tally {
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(32) as u64;
    let per = n.div_ceil(threads);
    let hs: Vec<_> = (0..threads)
        .map(|k| {
            let lo = base + k * per;
            let hi = (lo + per).min(base + n);
            std::thread::spawn(move || run_range(lo, hi, mutant))
        })
        .collect();
    let mut t = Tally::default();
    for h in hs {
        merge(&mut t, h.join().unwrap());
    }
    t
}
