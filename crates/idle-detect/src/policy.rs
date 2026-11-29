//! What only the machine can decide.
//!
//! `translate` and `word` are the machine's whole contract with the proof, and the machine
//! owns every refusal in them. Both use the processor's own view (node-local alias windows
//! map differently per processor) and change nothing in the guest. `translate` answers only
//! for a cacheable access the processor would complete without an exception, and refuses
//! the rest: a TLB miss, an invalid page or a store to a clean page (`Fault`), uncached
//! (`Uncached`), and device, MMIO, ROM-device or staged-cache-line pages, or anything not
//! plain RAM (`Device`). A store is translated as a store. The physical address must keep
//! the virtual address's offset within the access size (an aligned access stays aligned);
//! one that does not is refused as `Device`. `allow_park` is asked last, only when the
//! snapshot has passed every other check.

use crate::types::{AccessKind, Reason, Snapshot};

pub trait Policy {
    /// The physical address `va` maps to for `kind`, or why the access cannot be proven.
    fn translate(&self, va: u64, kind: AccessKind) -> Result<u64, Reason>;

    /// The aligned 8-byte word at `pa` as a little-endian `u64` of the bytes in memory order
    /// (lane `i` is the byte at `pa + i`), or `None` if it is not plain RAM.
    fn word(&self, pa: u64) -> Option<u64>;

    /// May the machine park this processor now: boot holds, a debugger, `-icount`.
    fn allow_park(&self, s: &Snapshot) -> bool;
}
