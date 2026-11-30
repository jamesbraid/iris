//! Reading an idle-trace capture and asking the engine about every anchor in it.
//!
//! A capture is the text format of the idle-trace plugin: `B` opens a block, `G` gives the 32
//! registers, HI, LO and Status at its start, `I` an instruction word, `A` a data access (an
//! `sc` has two: memory before, then the value stored). Memory is rebuilt by applying the
//! accesses in order, so the first passes, whose stores hit bytes not yet seen, are skipped.
//! The anchor's memory holds only the bytes the capture touched; the proof reads no others.
//! The `replay_trace` example and `tests/stock.rs` both use this module.
#![allow(dead_code)]

use idle_detect::{AccessKind, Config, Engine, Outcome, Policy, Reason, Regs, Snapshot};
use std::collections::{BTreeMap, HashMap};

#[derive(Default, Clone)]
pub struct Mem {
    bytes: HashMap<u64, u8>,
}

impl Mem {
    pub fn put(&mut self, pa: u64, size: u8, val: u64) {
        for k in 0..size as u64 {
            self.bytes
                .insert(pa + k, (val >> (8 * (size as u64 - 1 - k))) as u8);
        }
    }
}

impl Policy for Mem {
    fn translate(&self, va: u64, _: AccessKind) -> Result<u64, Reason> {
        match va {
            // xkphys, cached coherent: the physical address is the low bits.
            v if v >> 59 == 0x15 => Ok(v & 0x0000_00ff_ffff_ffff),
            // KSEG0.
            v if (0xffff_ffff_8000_0000..0xffff_ffff_a000_0000).contains(&v) => {
                Ok(v - 0xffff_ffff_8000_0000)
            }
            _ => Err(Reason::Uncached),
        }
    }

    fn word(&self, pa: u64) -> Option<u64> {
        let mut w = 0u64;
        let mut seen = false;
        for k in 0..8 {
            if let Some(b) = self.bytes.get(&(pa + k)) {
                seen = true;
                w |= (*b as u64) << (8 * k);
            }
        }
        seen.then_some(w)
    }

    fn allow_park(&self, _: &Snapshot) -> bool {
        true
    }
}

fn hex(s: &str) -> u64 {
    u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap()
}

/// The rule sets asked about every anchor: name, `transient_stores`, `counters`.
pub const CONFIGS: [(&str, bool, bool); 4] = [
    ("default", false, false),
    ("transient", true, false),
    ("counters", false, true),
    ("both", true, true),
];

#[derive(Default, Debug)]
pub struct Summary {
    pub anchors: usize,
    pub blocks: usize,
    /// (rule set, "park" or "refused REASON") -> anchors.
    pub outcomes: BTreeMap<(&'static str, String), usize>,
    /// (rule set, anchor pc) -> parks.
    pub parked_pcs: BTreeMap<(&'static str, u64), usize>,
    /// Smallest and largest park under both rules, in words.
    pub inputs: Option<(usize, usize)>,
}

impl Summary {
    pub fn count(&self, rules: &str, outcome: &str) -> usize {
        self.outcomes
            .iter()
            .filter(|((r, o), _)| *r == rules && o == outcome)
            .map(|(_, n)| n)
            .sum()
    }
}

/// A `PA:SIZE:VALUE` written over the anchor's memory before each proof.
pub type Plant = (u64, u8, u64);

/// Ask the engine about every anchor at block number `skip` or later: a block start with
/// interrupts on, one unmasked line, kernel mode and no EXL or ERL.
pub fn replay(text: &str, skip: usize, plants: &[Plant]) -> Summary {
    let mut mem = Mem::default();
    let mut sum = Summary::default();
    let mut sc_old: HashMap<u64, ()> = HashMap::new();
    let mut block = 0usize;
    let mut pc = 0u64;
    for l in text.lines() {
        let p: Vec<&str> = l.split_whitespace().collect();
        match p.first().copied() {
            Some("B") => {
                block += 1;
                sum.blocks = block;
                pc = hex(p[1]);
            }
            Some("G") => {
                let v: Vec<u64> = p[1..].iter().map(|x| hex(x)).collect();
                let mut regs = Regs::default();
                regs.gpr.copy_from_slice(&v[..32]);
                regs.hi = v[32];
                regs.lo = v[33];
                judge(&mem, pc, &regs, v[34] as u32, block, skip, plants, &mut sum);
            }
            Some("I") => {
                if let Ok(pa) = mem.translate(hex(p[1]), AccessKind::Fetch) {
                    mem.put(pa, 4, hex(p[2]));
                }
            }
            Some("A") => {
                let (kind, pa, size, val) = (p[1], hex(p[3]), p[4].parse().unwrap(), hex(p[7]));
                if kind == "sc" {
                    // The first record is memory before; the second the value stored.
                    if sc_old.remove(&pa).is_some() {
                        mem.put(pa, size, val);
                    } else {
                        sc_old.insert(pa, ());
                    }
                } else {
                    mem.put(pa, size, val);
                }
            }
            _ => {}
        }
    }
    sum
}

#[allow(clippy::too_many_arguments)]
fn judge(
    mem: &Mem,
    pc: u64,
    regs: &Regs,
    status: u32,
    block: usize,
    skip: usize,
    plants: &[Plant],
    sum: &mut Summary,
) {
    let s = Snapshot {
        pc,
        kernel: true,
        ie: status & 1 != 0,
        im: (status >> 8) as u8,
        pending: 0,
        exl: status & 2 != 0,
        erl: status & 4 != 0,
        delay_slot: false,
        watch: false,
        status,
    };
    if !(s.ie && s.im != 0 && !s.exl && !s.erl) || block < skip {
        return;
    }
    sum.anchors += 1;
    let mut planted = mem.clone();
    for &(pa, size, val) in plants {
        planted.put(pa, size, val);
    }
    for (name, transient_stores, counters) in CONFIGS {
        let cfg = Config {
            max_insns: 8192,
            transient_stores,
            counters,
            ..Config::default()
        };
        let mut e = Engine::new(cfg);
        let out = match e.prove(&planted, regs, &s) {
            Outcome::Park(inp) => {
                if name == "both" {
                    let n = inp.len();
                    let (lo, hi) = sum.inputs.unwrap_or((n, n));
                    sum.inputs = Some((lo.min(n), hi.max(n)));
                }
                *sum.parked_pcs.entry((name, pc)).or_default() += 1;
                "park".to_string()
            }
            Outcome::Retry(r) | Outcome::Stop(r) => {
                if std::env::var("TRACE_DEBUG").is_ok() {
                    eprintln!("block {block} pc {pc:#x} {name}: {}", r.name());
                }
                format!("refused {}", r.name())
            }
        };
        *sum.outcomes.entry((name, out)).or_default() += 1;
    }
}
