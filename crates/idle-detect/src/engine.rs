//! The per-processor engine: which interrupts nominate a loop, the retries at the anchor,
//! and the back-off.

use crate::config::Config;
use crate::park::Input;
use crate::policy::Policy;
use crate::proof::{prove_from_state, Words};
use crate::types::{Reason, Regs, Snapshot};

/// What the emulator does next after [`Engine::prove`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome<'a> {
    /// Disarm and park the processor on these words: every aligned 8-byte word the pass
    /// read, instruction words included, at least one. Valid until the next call on the engine.
    Park(&'a [Input]),
    /// Stay armed: try again the next time the processor reaches the anchor.
    Retry(Reason),
    /// Disarm and run on.
    Stop(Reason),
}

/// One processor's detector. Thread-confined; nothing here locks, and only `new` allocates.
pub struct Engine {
    cfg: Config,
    /// Kernel-mode interrupts still to ignore.
    skip: u32,
    /// The next `skip` after a refusal.
    next_skip: u32,
    /// Proofs refused since the last nomination.
    tries: u8,
    /// Counter words the last park leaves frozen.
    counters: usize,
    words: Words,
}

impl Engine {
    pub fn new(mut cfg: Config) -> Engine {
        cfg.backoff_max = cfg.backoff_max.max(cfg.backoff_min);
        Engine {
            cfg,
            skip: 0,
            next_skip: 0,
            tries: 0,
            counters: 0,
            words: Words::new(),
        }
    }

    /// An external interrupt is being taken. `s` is the state it interrupts. True means
    /// arm a breakpoint at `s.pc`, the anchor, replacing any armed before.
    pub fn nominate<P: Policy>(&mut self, pol: &P, s: &Snapshot) -> bool {
        self.counters = 0;
        if !s.kernel || !s.ie || s.im == 0 || s.exl || s.erl {
            return false;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        if !pol.allow_park(s) {
            return false;
        }
        self.tries = 0;
        true
    }

    /// The processor reached the armed anchor: `s.pc` is the anchor. Prove the loop from
    /// its registers and `s`.
    pub fn prove<P: Policy>(&mut self, pol: &P, regs: &Regs, s: &Snapshot) -> Outcome<'_> {
        self.counters = 0;
        match prove_from_state(pol, &self.cfg, regs, s, &mut self.words) {
            Ok((n, k)) => {
                self.next_skip = 0;
                self.counters = k;
                Outcome::Park(&self.words.inputs()[..n])
            }
            Err(r) => {
                self.tries = self.tries.saturating_add(1);
                if self.tries <= self.cfg.retries {
                    return Outcome::Retry(r);
                }
                self.back_off();
                Outcome::Stop(r)
            }
        }
    }

    /// How many of the last park's inputs are counters it leaves as they were (`counters`
    /// rule); 0 when not parked: after a refusal, `nominate` or `reset`.
    pub fn park_counters(&self) -> usize {
        self.counters
    }

    /// The breakpoint armed after `nominate` was not hit: the processor took an exception
    /// first, or ran on without reaching it.
    pub fn breakpoint_not_hit(&mut self) {
        self.back_off();
    }

    /// Forget the back-off: a reset or a snapshot load.
    pub fn reset(&mut self) {
        self.skip = 0;
        self.next_skip = 0;
        self.counters = 0;
    }

    fn back_off(&mut self) {
        let c = &self.cfg;
        self.next_skip = self
            .next_skip
            .saturating_mul(2)
            .clamp(c.backoff_min, c.backoff_max);
        self.skip = self.next_skip;
    }
}
