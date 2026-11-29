//! Tunables. Each default is a tuning value, not a hardware fact.

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// More proofs at later visits to the anchor after a refusal, before giving up.
    pub retries: u8,
    /// Kernel-mode interrupts to skip after the first refusal; doubles per further
    /// refusal in a row up to `backoff_max`. A park resets it.
    pub backoff_min: u32,
    /// Raised to `backoff_min` if it is lower.
    pub backoff_max: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            retries: 8,
            backoff_min: 2,
            backoff_max: 64,
        }
    }
}
