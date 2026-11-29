//! The per-processor engine: which interrupts nominate a loop, and the back-off.

use crate::config::Config;
use crate::policy::Policy;
use crate::types::Snapshot;

/// One processor's detector. Thread-confined; nothing here locks or allocates.
pub struct Engine {
    cfg: Config,
    /// Kernel-mode interrupts still to ignore.
    skip: u32,
    /// The next `skip` after a refusal.
    next_skip: u32,
}

impl Engine {
    pub fn new(mut cfg: Config) -> Engine {
        cfg.backoff_max = cfg.backoff_max.max(cfg.backoff_min);
        Engine {
            cfg,
            skip: 0,
            next_skip: 0,
        }
    }

    /// An external interrupt is being taken. `s` is the state it interrupts. True means
    /// arm a breakpoint at `s.pc`, the anchor, replacing any armed before.
    pub fn nominate<P: Policy>(&mut self, pol: &P, s: &Snapshot) -> bool {
        if !s.kernel || !s.ie || s.im == 0 || s.exl || s.erl {
            return false;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        pol.allow_park(s)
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
