//! The brute-force check of a park: run the simulator on from the park point with the world
//! frozen and see whether skipping those passes could be seen.
//!
//! A park is sound when three passes in a row run the same instructions and accesses, none
//! meets a hazard, an exception or an interrupt, Status differs from the anchor's only in IE
//! throughout and is back at the end of each, memory is back as it was at the end of each,
//! every byte a pass reads before writing is a listed input holding what memory held, and a
//! byte a store changes is within the stack window.
//!
//! `transient` lets a byte change and come back anywhere; `counters` lets words end a pass
//! changed, which the oracle checks by running the passes again with other values in them.
#![allow(dead_code)]

use super::sim::{Machine, Step};
use super::Park;
use idle_detect::{AccessKind, Policy, Reason};
use std::collections::HashSet;

const BOUND: usize = 4096;
const PASSES: usize = 3;

/// The simulator's memory as the machine's policy: a hold is a decision, the rest is RAM.
pub struct SimPolicy<'a> {
    pub m: &'a Machine,
    pub hold: bool,
}

impl Policy for SimPolicy<'_> {
    fn translate(&self, va: u64, _: AccessKind) -> Result<u64, Reason> {
        match self.m.translate(va) {
            Some((pa, true)) => Ok(pa),
            Some((_, false)) => Err(Reason::Uncached),
            None => Err(Reason::Fault),
        }
    }

    fn word(&self, pa: u64) -> Option<u64> {
        let b = self.m.mem.get(pa as usize..pa as usize + 8)?;
        Some(u64::from_le_bytes(b.try_into().unwrap()))
    }

    fn allow_park(&self, _: &idle_detect::Snapshot) -> bool {
        !self.hold
    }
}

/// Is byte `b` in a listed input's read lanes?
fn covered(park: &Park, b: u64) -> bool {
    let word = b & !7;
    park.inputs()
        .iter()
        .any(|i| i.word == word && i.mask & (1 << (b & 7)) != 0)
}

/// What the caller asked the proof to allow beyond the stack window.
#[derive(Clone, Copy, Default, Debug)]
pub struct Rules {
    pub transient: bool,
    pub counters: bool,
}

/// Per instruction: its address, the word fetched there and its data access.
type Trace = Vec<(u64, u32, Option<(bool, u64, u8)>)>;

/// Values put into the counter words to see whether anything depends on them.
const PERTURB: [u64; 7] = [
    0,
    !0,
    1,
    0x8000_0000,
    0x7fff_ffff,
    0x0123_4567_89ab_cdef,
    0xfedc_ba98_7654_3210,
];

/// One pass from the anchor on `m`: its trace, and the words a store changed outside the
/// stack window at some point.
fn one_pass(
    m: &mut Machine,
    park: Option<&Park>,
    m0: &Machine,
    window: u64,
) -> Result<(Trace, HashSet<u64>), &'static str> {
    let (anchor, sp, s0) = (m0.pc, m0.gpr[29], m0.status());
    let mut trace = vec![];
    let mut written = HashSet::new();
    let mut moved = HashSet::new();
    for n in 0.. {
        if n == BOUND {
            return Err("the pass does not return to the anchor");
        }
        let Step {
            pc,
            word,
            access,
            hazard,
            excepted,
            ..
        } = m.step();
        if hazard || excepted {
            return Err("a hazard, an exception or an interrupt");
        }
        if (m.status() ^ s0) & !1 != 0 {
            return Err("Status changed beyond IE");
        }
        let pa = m.translate(pc).unwrap().0;
        if let Some(park) = park {
            if !(pa..pa + 4).all(|b| covered(park, b)) {
                return Err("an instruction word is not an input");
            }
        }
        if let Some(a) = access {
            let bytes = a.pa..a.pa + a.size as u64;
            if a.store {
                if park.is_some_and(|p| !bytes.clone().all(|b| covered(p, b))) {
                    return Err("a stored byte is not an input");
                }
                let off = a.va.wrapping_sub(sp.wrapping_sub(window));
                let inside = off + a.size as u64 <= 2 * window;
                if !inside
                    && bytes
                        .clone()
                        .any(|b| m.mem[b as usize] != m0.mem[b as usize])
                {
                    moved.insert(a.pa & !7);
                }
                written.extend(bytes);
            } else if park.is_some_and(|p| {
                bytes
                    .into_iter()
                    .any(|b| !written.contains(&b) && !covered(p, b))
            }) {
                return Err("a byte read before it was written is not an input");
            }
        }
        trace.push((pc, word, access.map(|a| (a.store, a.pa, a.size))));
        if m.pc == anchor && m.delay.is_none() {
            break;
        }
    }
    if m.status() != s0 {
        return Err("Status is not back at the end of a pass");
    }
    Ok((trace, moved))
}

/// The bytes that differ between two memories, as the 8-byte words that hold them: pages
/// that compare equal are skipped whole.
fn differing_words(a: &Machine, b: &Machine) -> HashSet<u64> {
    let mut out = HashSet::new();
    for (k, (x, y)) in a.mem.chunks(256).zip(b.mem.chunks(256)).enumerate() {
        if x != y {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                if p != q {
                    out.insert((k * 256 + i) as u64 & !7);
                }
            }
        }
    }
    out
}

/// `Ok` if the park is sound at `m0`, else why it is not. `window` is the stack window.
pub fn check(m0: &Machine, park: &Park, window: u64, rules: Rules) -> Result<(), &'static str> {
    for i in park.inputs() {
        for lane in (0..8).filter(|l| i.mask & (1 << l) != 0) {
            if m0.mem[(i.word + lane) as usize] != (i.img >> (8 * lane)) as u8 {
                return Err("an input's image is not what memory held");
            }
        }
    }
    let mut m = m0.clone();
    let mut first: Trace = vec![];
    let mut counters = HashSet::new();
    for pass in 0..PASSES {
        let (trace, moved) = one_pass(&mut m, Some(park), m0, window)?;
        let dirty = differing_words(&m, m0);
        if pass == 0 {
            if !dirty.is_empty() && !rules.counters {
                return Err("memory differs from the park at the end of a pass");
            }
            counters = dirty.clone();
            first = trace;
        } else if trace != first {
            return Err("a later pass differs from the first");
        }
        // Words other than the counters are back; the counters are the words that changed.
        if !dirty.is_subset(&counters) {
            return Err("memory differs from the park at the end of a pass");
        }
        if !rules.transient && moved.iter().any(|w| !counters.contains(w)) {
            return Err("a byte changed outside the stack window");
        }
    }
    // The machine bounds a park by this count on several processors: it must be exact.
    if park.1 != counters.len() {
        return Err("the park misreports how many counters it leaves frozen");
    }
    if counters.is_empty() {
        return Ok(());
    }
    // Nothing the pass does may depend on a counter's value: other values, same passes.
    for v in PERTURB {
        let mut mp = m0.clone();
        for &w in &counters {
            mp.write_mem(w, v, 8);
        }
        for _ in 0..PASSES {
            let (trace, _) = one_pass(&mut mp, None, m0, window)
                .map_err(|_| "a pass with other counter values fails")?;
            if trace != first {
                return Err("the pass depends on a counter's value");
            }
            if !differing_words(&mp, m0).is_subset(&counters) {
                return Err("a pass with other counter values changes other memory");
            }
        }
    }
    Ok(())
}
