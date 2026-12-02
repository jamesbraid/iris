//! The brute-force check of a park: run the simulator on from the park point with the world
//! frozen and see whether skipping those passes could be seen.
//!
//! A park is sound when three passes in a row run the same instructions and accesses, none
//! meets a hazard, an exception or an interrupt, Status differs from the anchor's only in IE
//! throughout and is back at the end of each, memory is back as it was at the end of each,
//! every byte a pass reads before writing is a listed input holding what memory held, and a
//! byte a store changes is within the stack window.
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

type Trace = Vec<(u64, Option<(bool, u64, u8)>)>;

/// `Ok` if the park is sound at `m0`, else why it is not. `window` is the stack window.
pub fn check(m0: &Machine, park: &Park, window: u64) -> Result<(), &'static str> {
    for i in park.inputs() {
        for lane in (0..8).filter(|l| i.mask & (1 << l) != 0) {
            if m0.mem[(i.word + lane) as usize] != (i.img >> (8 * lane)) as u8 {
                return Err("an input's image is not what memory held");
            }
        }
    }
    let (mut m, anchor, sp, s0) = (m0.clone(), m0.pc, m0.gpr[29], m0.status());
    let mut first: Trace = vec![];
    for pass in 0..PASSES {
        let mut trace = vec![];
        let mut written = HashSet::new();
        for n in 0.. {
            if n == BOUND {
                return Err("the pass does not return to the anchor");
            }
            let Step {
                pc,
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
            if !(pa..pa + 4).all(|b| covered(park, b)) {
                return Err("an instruction word is not an input");
            }
            if let Some(a) = access {
                let bytes = a.pa..a.pa + a.size as u64;
                if a.store {
                    if !bytes.clone().all(|b| covered(park, b)) {
                        return Err("a stored byte is not an input");
                    }
                    let off = a.va.wrapping_sub(sp.wrapping_sub(window));
                    let inside = off + a.size as u64 <= 2 * window;
                    if !inside
                        && bytes
                            .clone()
                            .any(|b| m.mem[b as usize] != m0.mem[b as usize])
                    {
                        return Err("a byte changed outside the stack window");
                    }
                    written.extend(bytes);
                } else if bytes
                    .into_iter()
                    .any(|b| !written.contains(&b) && !covered(park, b))
                {
                    return Err("a byte read before it was written is not an input");
                }
            }
            trace.push((pc, access.map(|a| (a.store, a.pa, a.size))));
            if m.pc == anchor && m.delay.is_none() {
                break;
            }
        }
        if m.status() != s0 {
            return Err("Status is not back at the end of a pass");
        }
        if m.mem != m0.mem {
            return Err("memory differs from the park at the end of a pass");
        }
        if pass == 0 {
            first = trace;
        } else if trace != first {
            return Err("a later pass differs from the first");
        }
    }
    Ok(())
}
