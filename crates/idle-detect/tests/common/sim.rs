//! A small architectural MIPS simulator: the ground truth the fuzz judges the engine by.
//!
//! Written separately from the proof's interpreter on purpose, and to a smaller subset:
//! an instruction the proof refuses is a `hazard` here, an exception is `excepted`.
//! Memory is big-endian RAM at physical 0, seen through KSEG0 (cached) and KSEG1 (not).
#![allow(dead_code)]

use idle_detect::{Regs, Snapshot};

pub const KSEG0: u64 = 0xffff_ffff_8000_0000;
pub const KSEG1: u64 = 0xffff_ffff_a000_0000;
pub const MEM: usize = 0x2_0000;
const VECTOR: u64 = KSEG0 + 0x180;
const VECTOR_IRQ: u64 = KSEG0 + 0x200;

pub const ST_IE: u64 = 1;
pub const ST_EXL: u64 = 2;
pub const ST_ERL: u64 = 4;

#[derive(Clone)]
pub struct Machine {
    pub gpr: [u64; 32],
    pub hi: u64,
    pub lo: u64,
    pub pc: u64,
    /// Branch target waiting for the delay slot to finish.
    pub delay: Option<u64>,
    pub cp0: [u64; 32],
    pub mem: Vec<u8>,
    /// Pending interrupt lines.
    pub ip: u8,
    /// The open LL: address and size, and whether another access came between.
    pub link: Option<(u64, u8, bool)>,
    /// The branch-likely just executed was not taken: its delay slot is skipped.
    annul: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Access {
    pub store: bool,
    pub va: u64,
    pub pa: u64,
    pub size: u8,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Step {
    pub pc: u64,
    pub word: u32,
    pub access: Option<Access>,
    /// Something the proof must refuse: CP0, CACHE, LL, SC, FP, a trap, an unaligned half.
    pub hazard: bool,
    /// An exception or an interrupt was taken instead of the instruction.
    pub excepted: bool,
}

impl Machine {
    pub fn new() -> Machine {
        let mut m = Machine {
            gpr: [0; 32],
            hi: 0,
            lo: 0,
            pc: KSEG0 + 0x2000,
            delay: None,
            cp0: [0; 32],
            mem: vec![0; MEM],
            ip: 0,
            link: None,
            annul: false,
        };
        m.cp0[12] = ST_IE | 0xff00; // kernel, interrupts on, all lines unmasked
        m
    }

    pub fn status(&self) -> u64 {
        self.cp0[12]
    }

    pub fn set_status(&mut self, v: u64) {
        self.cp0[12] = v;
    }

    /// Status.KSU is kernel (0), and EXL or ERL force kernel mode.
    pub fn kernel(&self) -> bool {
        let s = self.cp0[12];
        s & (ST_EXL | ST_ERL) != 0 || (s >> 3) & 3 == 0
    }

    pub fn snapshot(&self) -> Snapshot {
        let s = self.cp0[12];
        Snapshot {
            pc: self.pc,
            kernel: self.kernel(),
            ie: s & ST_IE != 0,
            im: (s >> 8) as u8,
            pending: self.ip,
            exl: s & ST_EXL != 0,
            erl: s & ST_ERL != 0,
            delay_slot: self.delay.is_some(),
            watch: false,
            status: s as u32,
        }
    }

    pub fn regs(&self) -> Regs {
        Regs {
            gpr: self.gpr,
            hi: self.hi,
            lo: self.lo,
        }
    }

    pub fn load_code(&mut self, at: u64, words: &[u32]) {
        for (k, w) in words.iter().enumerate() {
            self.write_mem(at + 4 * k as u64, *w as u64, 4);
        }
    }

    pub fn read_mem(&self, paddr: u64, n: usize) -> u64 {
        self.mem[paddr as usize..][..n]
            .iter()
            .fold(0, |v, b| (v << 8) | *b as u64)
    }

    pub fn write_mem(&mut self, paddr: u64, v: u64, n: usize) {
        self.mem[paddr as usize..][..n].copy_from_slice(&v.to_be_bytes()[8 - n..]);
    }

    /// Physical address and whether the access is cached.
    pub fn translate(&self, va: u64) -> Option<(u64, bool)> {
        let (pa, cached) = if (KSEG0..KSEG1).contains(&va) {
            (va - KSEG0, true)
        } else if (KSEG1..KSEG1 + 0x2000_0000).contains(&va) {
            (va - KSEG1, false)
        } else {
            return None;
        };
        ((pa as usize) < MEM).then_some((pa, cached))
    }

    fn exception(&mut self, s: &mut Step) {
        self.cp0[14] = self.pc;
        self.cp0[12] |= ST_EXL;
        self.pc = VECTOR;
        self.delay = None;
        s.excepted = true;
        s.access = None;
    }

    /// Run one instruction, or take a pending enabled interrupt instead.
    pub fn step(&mut self) -> Step {
        let mut s = Step {
            pc: self.pc,
            ..Step::default()
        };
        let st = self.cp0[12];
        if self.delay.is_none()
            && st & ST_IE != 0
            && st & (ST_EXL | ST_ERL) == 0
            && self.ip & (st >> 8) as u8 != 0
        {
            self.cp0[14] = self.pc;
            self.cp0[12] |= ST_EXL;
            self.pc = VECTOR_IRQ;
            s.excepted = true;
            return s;
        }
        let Some((pc_pa, _)) = self.translate(self.pc) else {
            self.exception(&mut s);
            return s;
        };
        let w = self.read_mem(pc_pa, 4) as u32;
        s.word = w;
        let slot = self.delay.take();
        let pc = self.pc;
        self.annul = false;
        self.exec(w, &mut s);
        if s.excepted {
            return s;
        }
        self.pc = if self.annul {
            pc + 8
        } else {
            slot.unwrap_or(pc + 4)
        };
        self.gpr[0] = 0;
        s
    }

    fn exec(&mut self, w: u32, s: &mut Step) {
        let op = w >> 26;
        let rs = ((w >> 21) & 31) as usize;
        let rt = ((w >> 16) & 31) as usize;
        let rd = ((w >> 11) & 31) as usize;
        let sh = (w >> 6) & 31;
        let f = w & 63;
        let imm = (w & 0xffff) as i16 as i64 as u64;
        let immu = (w & 0xffff) as u64;
        let g = self.gpr;
        let sx32 = |v: u64| v as u32 as i32 as i64 as u64;
        let branch = |m: &mut Machine, taken: bool, off: u64| {
            m.delay = Some(if taken {
                (m.pc + 4).wrapping_add(off << 2)
            } else {
                m.pc + 8
            });
        };
        match op {
            0 => match f {
                0 => self.gpr[rd] = sx32(g[rt] << sh),
                56 => self.gpr[rd] = g[rt] << sh,
                58 => self.gpr[rd] = g[rt] >> sh,
                2 => self.gpr[rd] = sx32((g[rt] as u32 >> sh) as u64),
                8 => self.delay = Some(g[rs]),
                9 => {
                    self.delay = Some(g[rs]);
                    self.gpr[rd] = self.pc + 8;
                }
                10 => {
                    if g[rt] == 0 {
                        self.gpr[rd] = g[rs]
                    }
                }
                11 => {
                    if g[rt] != 0 {
                        self.gpr[rd] = g[rs]
                    }
                }
                12 | 13 => {
                    self.exception(s);
                    s.hazard = true;
                }
                15 => {}
                // DIV and DIVU: a zero divisor or an overflow is unpredictable, so a hazard.
                26 | 27 => {
                    let (n, d) = (g[rs] as u32, g[rt] as u32);
                    let r = if f == 26 {
                        (n as i32)
                            .checked_div(d as i32)
                            .zip((n as i32).checked_rem(d as i32))
                            .map(|(q, m)| (q as u32, m as u32))
                    } else {
                        n.checked_div(d).zip(n.checked_rem(d))
                    };
                    match r {
                        Some((q, m)) => {
                            self.lo = sx32(q as u64);
                            self.hi = sx32(m as u64);
                        }
                        None => s.hazard = true,
                    }
                }
                33 => self.gpr[rd] = sx32(g[rs].wrapping_add(g[rt])),
                35 => self.gpr[rd] = sx32(g[rs].wrapping_sub(g[rt])),
                36 => self.gpr[rd] = g[rs] & g[rt],
                37 => self.gpr[rd] = g[rs] | g[rt],
                38 => self.gpr[rd] = g[rs] ^ g[rt],
                42 => self.gpr[rd] = ((g[rs] as i64) < (g[rt] as i64)) as u64,
                43 => self.gpr[rd] = (g[rs] < g[rt]) as u64,
                _ => self.reserved(s),
            },
            1 => match rt {
                0 => branch(self, (g[rs] as i64) < 0, imm),
                1 => branch(self, (g[rs] as i64) >= 0, imm),
                _ => self.reserved(s),
            },
            2 | 3 => {
                self.delay = Some((self.pc & !0x0fff_ffff) | ((w as u64 & 0x03ff_ffff) << 2));
                if op == 3 {
                    self.gpr[31] = self.pc + 8;
                }
            }
            4 => branch(self, g[rs] == g[rt], imm),
            5 => branch(self, g[rs] != g[rt], imm),
            20 | 21 => {
                let taken = (g[rs] == g[rt]) == (op == 20);
                if taken {
                    branch(self, true, imm);
                } else {
                    self.annul = true;
                }
            }
            6 => branch(self, (g[rs] as i64) <= 0, imm),
            7 => branch(self, (g[rs] as i64) > 0, imm),
            9 => self.gpr[rt] = sx32(g[rs].wrapping_add(imm)),
            10 => self.gpr[rt] = ((g[rs] as i64) < (imm as i64)) as u64,
            11 => self.gpr[rt] = (g[rs] < imm) as u64,
            12 => self.gpr[rt] = g[rs] & immu,
            13 => self.gpr[rt] = g[rs] | immu,
            14 => self.gpr[rt] = g[rs] ^ immu,
            15 => self.gpr[rt] = sx32(immu << 16),
            16 => self.cop0(w, s),
            32 | 33 | 36 | 37 | 35 | 39 | 55 => {
                let size = match op {
                    32 | 36 => 1,
                    33 | 37 => 2,
                    35 | 39 => 4,
                    _ => 8,
                };
                if let Some(l) = self.link.as_mut() {
                    l.2 = true;
                }
                let Some(v) = self.mem_access(s, g[rs].wrapping_add(imm), size, false, 0) else {
                    return;
                };
                self.gpr[rt] = match op {
                    32 => v as u8 as i8 as i64 as u64,
                    33 => v as u16 as i16 as i64 as u64,
                    35 => sx32(v),
                    _ => v,
                };
            }
            40 | 41 | 43 | 63 => {
                let size = match op {
                    40 => 1,
                    41 => 2,
                    43 => 4,
                    _ => 8,
                };
                let v = g[rt]
                    & if size == 8 {
                        u64::MAX
                    } else {
                        (1u64 << (8 * size)) - 1
                    };
                if let Some(l) = self.link.as_mut() {
                    l.2 = true;
                }
                self.mem_access(s, g[rs].wrapping_add(imm), size, true, v);
            }
            // PREF has no effect and no exception.
            51 => {}
            // LL and LLD: the link is the processor's own, one at a time.
            48 | 52 => {
                let size = if op == 48 { 4 } else { 8 };
                let va = g[rs].wrapping_add(imm);
                if matches!(self.link, Some((_, _, false))) {
                    s.hazard = true;
                }
                let Some(v) = self.mem_access(s, va, size, false, 0) else {
                    return;
                };
                self.link = Some((va, size, false));
                self.gpr[rt] = if op == 48 { sx32(v) } else { v };
            }
            // SC and SCD: stores only on an intact link and never fails, as the proof
            // assumes; an access in between is unpredictable.
            56 | 60 => {
                let size = if op == 56 { 4 } else { 8 };
                let va = g[rs].wrapping_add(imm);
                match self.link.take() {
                    Some((a, n, false)) if a == va && n == size => {
                        let v = g[rt]
                            & if size == 8 {
                                u64::MAX
                            } else {
                                (1u64 << (8 * size)) - 1
                            };
                        self.mem_access(s, va, size, true, v);
                        self.gpr[rt] = 1;
                    }
                    _ => s.hazard = true,
                }
            }
            // CACHE, the unaligned halves and the coprocessors.
            47 | 34 | 38 | 17 | 49 | 53 | 57 | 61 => s.hazard = true,
            _ => self.reserved(s),
        }
    }

    fn reserved(&mut self, s: &mut Step) {
        self.exception(s);
        s.hazard = true;
    }

    fn cop0(&mut self, w: u32, s: &mut Step) {
        let (rs, rt, rd) = (
            (w >> 21) & 31,
            ((w >> 16) & 31) as usize,
            ((w >> 11) & 31) as usize,
        );
        // Status is the one register a pass may use; the oracle watches what it writes.
        s.hazard = rd != 12 || rs == 16;
        match rs {
            0 => self.gpr[rt] = self.cp0[rd] as u32 as i32 as i64 as u64,
            4 => {
                self.cp0[rd] = if rd == 12 {
                    self.gpr[rt] as u32 as u64
                } else {
                    self.gpr[rt]
                }
            }
            // ERET, WAIT and the TLB operations.
            16 => {}
            _ => self.reserved(s),
        }
    }

    /// Perform a data access; on a bad address raise an exception and return None.
    fn mem_access(&mut self, s: &mut Step, va: u64, size: u8, store: bool, v: u64) -> Option<u64> {
        let pa = self.translate(va).map(|t| t.0);
        let Some(pa) = pa.filter(|pa| pa % size as u64 == 0) else {
            self.exception(s);
            s.hazard = true;
            return None;
        };
        if self.translate(va).is_some_and(|t| !t.1) {
            s.hazard = true;
        }
        s.access = Some(Access {
            store,
            va,
            pa,
            size,
        });
        if store {
            self.write_mem(pa, v, size as usize);
            Some(v)
        } else {
            Some(self.read_mem(pa, size as usize))
        }
    }
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}
