//! What only the machine can decide.

use crate::types::Snapshot;

/// Callbacks the machine supplies.
pub trait Policy {
    /// May the machine park this processor now: boot holds, a debugger, `-icount`.
    fn allow_park(&self, s: &Snapshot) -> bool;
}
