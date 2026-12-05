//! Tunables. Each default is a tuning value, not a hardware fact.

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Instructions one pass may run before it is refused as not repeating.
    pub max_insns: u32,
    /// Stores may change and restore bytes only within this many bytes of sp at the anchor.
    pub stack_window: u64,
    /// More proofs at later visits to the anchor after a refusal, before giving up.
    pub retries: u8,
    /// Kernel-mode interrupts to skip after the first refusal; doubles per further
    /// refusal in a row up to `backoff_max`. A park resets it.
    pub backoff_min: u32,
    /// Raised to `backoff_min` if it is lower.
    pub backoff_max: u32,
    /// Let a store change a byte anywhere in RAM if the pass restores it by its end (a lock
    /// taken and released), not only within `stack_window` of sp.
    pub transient_stores: bool,
    /// Park a pass that leaves up to 8 counters changed if nothing in it depends on their
    /// values. A peer that reads them sees a stall, so the SMP machine should bound the park.
    pub counters: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            max_insns: 4096,
            stack_window: 1024,
            retries: 8,
            backoff_min: 2,
            backoff_max: 64,
            transient_stores: false,
            counters: false,
        }
    }
}
