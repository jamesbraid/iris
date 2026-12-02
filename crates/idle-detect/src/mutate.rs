//! Test-only fault injection: weaken one refusal so a test can show it notices.
//!
//! Without the `mutate` feature `on` is a constant false and every use folds away.

use crate::types::Reason;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "mutate"), allow(dead_code))]
pub enum Mutant {
    /// Do not refuse for this reason: the gate opens, or the instruction does nothing.
    Allow(Reason),
    SkipRegsCheck,
    SkipHiLoCheck,
    SkipCleanCheck,
    SkipStackWindow,
    /// Do not compare Status at the end of the pass with the anchor's.
    SkipStatusCheck,
    /// Leave the words the pass only stored to out of the park's inputs.
    SkipStoreInputs,
    /// Panic inside the next C entry that runs under the guard (not a weakening).
    PanicInGuard,
}

#[cfg(feature = "mutate")]
mod imp {
    use super::Mutant;
    use std::cell::Cell;

    std::thread_local! {
        static ACTIVE: Cell<Option<Mutant>> = const { Cell::new(None) };
    }

    /// Weaken exactly this refusal on this thread (`None`: none).
    pub fn set(m: Option<Mutant>) {
        ACTIVE.with(|a| a.set(m));
    }

    pub fn on(m: Mutant) -> bool {
        ACTIVE.with(|a| a.get() == Some(m))
    }
}

#[cfg(feature = "mutate")]
pub use imp::set;

#[inline(always)]
pub(crate) fn on(m: Mutant) -> bool {
    #[cfg(feature = "mutate")]
    {
        imp::on(m)
    }
    #[cfg(not(feature = "mutate"))]
    {
        let _ = m;
        false
    }
}
