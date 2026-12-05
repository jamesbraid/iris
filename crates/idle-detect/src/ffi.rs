//! The C ABI: `include/idle_detect.h` is the header, written by hand; `tools/check-header`
//! compares it with cbindgen's. The only unsafe code in the crate: every entry takes raw
//! pointers from C and trusts the caller as the header says. Not part of the Rust API.
#![allow(unsafe_code)]
#![allow(clippy::missing_safety_doc)]
// The constants are for C; Rust uses the enums.
#![allow(dead_code)]

use std::boxed::Box;
use std::cell::UnsafeCell;
use std::ffi::{c_char, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::mutate::{on, Mutant};
use crate::{AccessKind, Config, Engine, Input, Outcome, Policy, Reason, Regs, Snapshot};

pub const IDLE_DETECT_ABI_VERSION: u32 = 2;

/// `idle_detect_prove` results.
pub const IDLE_DETECT_PARK: u32 = 0;
pub const IDLE_DETECT_RETRY: u32 = 1;
pub const IDLE_DETECT_STOP: u32 = 2;

/// `translate`'s `kind`.
pub const IDLE_DETECT_FETCH: u32 = 0;
pub const IDLE_DETECT_LOAD: u32 = 1;
pub const IDLE_DETECT_STORE: u32 = 2;

/// The reasons a `translate` callback gives.
pub const IDLE_DETECT_FAULT: u32 = 8;
pub const IDLE_DETECT_UNCACHED: u32 = 9;
pub const IDLE_DETECT_DEVICE: u32 = 10;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IdleDetectSnapshot {
    pub pc: u64,
    pub kernel: u8,
    pub ie: u8,
    pub im: u8,
    pub pending: u8,
    pub exl: u8,
    pub erl: u8,
    pub delay_slot: u8,
    pub watch: u8,
    pub status: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IdleDetectRegs {
    pub gpr: [u64; 32],
    pub hi: u64,
    pub lo: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IdleDetectConfig {
    pub abi_version: u32,
    pub struct_size: u32,
    pub stack_window: u64,
    pub max_insns: u32,
    pub backoff_min: u32,
    pub backoff_max: u32,
    pub retries: u8,
    pub transient_stores: u8,
    pub counters: u8,
}

/// The machine's side. `ctx` is passed to every callback.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct IdleDetectPolicy {
    pub abi_version: u32,
    pub struct_size: u32,
    pub ctx: *mut c_void,
    /// Returns 1 and `*pa`, or 0 and `*why`, an `IDLE_DETECT_FAULT`, `IDLE_DETECT_UNCACHED` or `IDLE_DETECT_DEVICE`.
    pub translate: Option<unsafe extern "C" fn(*mut c_void, u64, u32, *mut u64, *mut u32) -> u8>,
    /// Returns 1 and `*out`, or 0 for an address that is not plain RAM.
    pub word: Option<unsafe extern "C" fn(*mut c_void, u64, *mut u64) -> u8>,
    /// May be NULL: allowed.
    pub allow_park: Option<unsafe extern "C" fn(*mut c_void, *const IdleDetectSnapshot) -> u8>,
}

/// One word the park waits on: lane `i` of `img` is the byte at `word + i`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct IdleDetectInput {
    pub word: u64,
    pub img: u64,
    pub mask: u8,
}

// The park's words are the Rust `Input`s themselves: same fields, same order.
const _: () = {
    use std::mem::{align_of, offset_of};
    assert!(size_of::<Input>() == size_of::<IdleDetectInput>());
    assert!(align_of::<Input>() == align_of::<IdleDetectInput>());
    assert!(offset_of!(Input, word) == offset_of!(IdleDetectInput, word));
    assert!(offset_of!(Input, img) == offset_of!(IdleDetectInput, img));
    assert!(offset_of!(Input, mask) == offset_of!(IdleDetectInput, mask));
};

struct State {
    e: Engine,
    /// The last park's words, inside `e`, and how many: valid until the next call.
    park: (*const IdleDetectInput, usize),
    /// A panic left the engine in an unknown state: every call is refused from now on.
    broken: bool,
}

/// One call at a time: `busy` refuses a second one (from a callback, or another thread)
/// without touching `state`.
pub struct IdleDetectEngine {
    busy: AtomicBool,
    state: UnsafeCell<State>,
}

/// Run `f` on the engine behind `e`, or answer `refused` if `e` is NULL, a call is already
/// running on it, an earlier call panicked, or `f` panics.
unsafe fn guard<R: Copy>(
    e: *mut IdleDetectEngine,
    refused: R,
    f: impl FnOnce(&mut State) -> R,
) -> R {
    let Some(h) = e.as_ref() else {
        return refused;
    };
    if h.busy.swap(true, Ordering::Acquire) {
        return refused;
    }
    // SAFETY: `busy` makes this the only access to the state until it is cleared below.
    let st = &mut *h.state.get();
    let r = if st.broken {
        refused
    } else {
        match catch_unwind(AssertUnwindSafe(|| {
            if on(Mutant::PanicInGuard) {
                panic!("injected");
            }
            f(&mut *st)
        })) {
            Ok(r) => r,
            Err(_) => {
                st.broken = true;
                st.park = (std::ptr::null(), 0);
                refused
            }
        }
    };
    h.busy.store(false, Ordering::Release);
    r
}

struct CPolicy<'a>(&'a IdleDetectPolicy);

impl Policy for CPolicy<'_> {
    fn translate(&self, va: u64, kind: AccessKind) -> Result<u64, Reason> {
        let Some(f) = self.0.translate else {
            return Err(Reason::Device);
        };
        let (mut pa, mut why) = (0u64, 0u32);
        // SAFETY: the caller of every entry promises the callbacks and `ctx` are valid.
        if unsafe { f(self.0.ctx, va, kind as u32, &mut pa, &mut why) } != 0 {
            return Ok(pa);
        }
        Err(Reason::ALL
            .get(why as usize)
            .copied()
            .unwrap_or(Reason::Device))
    }

    fn word(&self, pa: u64) -> Option<u64> {
        let mut out = 0u64;
        // SAFETY: as above.
        let ok = unsafe { self.0.word?(self.0.ctx, pa, &mut out) };
        (ok != 0).then_some(out)
    }

    fn allow_park(&self, s: &Snapshot) -> bool {
        // SAFETY: as above.
        self.0
            .allow_park
            .is_none_or(|f| unsafe { f(self.0.ctx, &to_c_snap(s)) } != 0)
    }
}

fn policy_ok(p: &IdleDetectPolicy) -> bool {
    p.abi_version == IDLE_DETECT_ABI_VERSION
        && p.struct_size as usize == size_of::<IdleDetectPolicy>()
}

fn to_c_snap(s: &Snapshot) -> IdleDetectSnapshot {
    IdleDetectSnapshot {
        pc: s.pc,
        kernel: s.kernel as u8,
        ie: s.ie as u8,
        im: s.im,
        pending: s.pending,
        exl: s.exl as u8,
        erl: s.erl as u8,
        delay_slot: s.delay_slot as u8,
        watch: s.watch as u8,
        status: s.status,
    }
}

fn from_c_snap(s: &IdleDetectSnapshot) -> Snapshot {
    Snapshot {
        pc: s.pc,
        kernel: s.kernel != 0,
        ie: s.ie != 0,
        im: s.im,
        pending: s.pending,
        exl: s.exl != 0,
        erl: s.erl != 0,
        delay_slot: s.delay_slot != 0,
        watch: s.watch != 0,
        status: s.status,
    }
}

fn from_c_regs(r: &IdleDetectRegs) -> Regs {
    Regs {
        gpr: r.gpr,
        hi: r.hi,
        lo: r.lo,
    }
}

/// Fill `out` with the defaults.
#[no_mangle]
pub unsafe extern "C" fn idle_detect_config_default(out: *mut IdleDetectConfig) {
    let Some(out) = out.as_mut() else {
        return;
    };
    let d = Config::default();
    *out = IdleDetectConfig {
        abi_version: IDLE_DETECT_ABI_VERSION,
        struct_size: size_of::<IdleDetectConfig>() as u32,
        stack_window: d.stack_window,
        max_insns: d.max_insns,
        backoff_min: d.backoff_min,
        backoff_max: d.backoff_max,
        retries: d.retries,
        transient_stores: d.transient_stores as u8,
        counters: d.counters as u8,
    };
}

/// One engine for one processor, or NULL if `cfg` is NULL or from another version of the
/// header. Free it with `idle_detect_engine_free`.
#[no_mangle]
pub unsafe extern "C" fn idle_detect_engine_new(
    cfg: *const IdleDetectConfig,
) -> *mut IdleDetectEngine {
    let Some(c) = cfg.as_ref() else {
        return std::ptr::null_mut();
    };
    if c.abi_version != IDLE_DETECT_ABI_VERSION
        || c.struct_size as usize != size_of::<IdleDetectConfig>()
    {
        return std::ptr::null_mut();
    }
    let cfg = Config {
        max_insns: c.max_insns,
        stack_window: c.stack_window,
        retries: c.retries,
        backoff_min: c.backoff_min,
        backoff_max: c.backoff_max,
        transient_stores: c.transient_stores != 0,
        counters: c.counters != 0,
    };
    Box::into_raw(Box::new(IdleDetectEngine {
        busy: AtomicBool::new(false),
        state: UnsafeCell::new(State {
            e: Engine::new(cfg),
            park: (std::ptr::null(), 0),
            broken: false,
        }),
    }))
}

/// Free an engine. Not from a callback of one of its own calls.
#[no_mangle]
pub unsafe extern "C" fn idle_detect_engine_free(e: *mut IdleDetectEngine) {
    if !e.is_null() {
        drop(Box::from_raw(e));
    }
}

/// An external interrupt is being taken in the state `s`. Returns 1 to arm a breakpoint at
/// `s->pc`, the anchor, or 0.
#[no_mangle]
pub unsafe extern "C" fn idle_detect_nominate(
    e: *mut IdleDetectEngine,
    p: *const IdleDetectPolicy,
    s: *const IdleDetectSnapshot,
) -> u8 {
    let (Some(p), Some(s)) = (p.as_ref(), s.as_ref()) else {
        return 0;
    };
    guard(e, 0, |st| {
        st.park = (std::ptr::null(), 0);
        (policy_ok(p) && st.e.nominate(&CPolicy(p), &from_c_snap(s))) as u8
    })
}

/// The breakpoint armed after `idle_detect_nominate` was not hit.
#[no_mangle]
pub unsafe extern "C" fn idle_detect_breakpoint_not_hit(e: *mut IdleDetectEngine) {
    guard(e, (), |st| st.e.breakpoint_not_hit());
}

/// A reset or a snapshot load.
#[no_mangle]
pub unsafe extern "C" fn idle_detect_reset(e: *mut IdleDetectEngine) {
    guard(e, (), |st| {
        st.park = (std::ptr::null(), 0);
        st.e.reset();
    });
}

/// The processor reached the armed anchor, `s->pc`. Returns `IDLE_DETECT_PARK`,
/// `IDLE_DETECT_RETRY` or `IDLE_DETECT_STOP`; for the last two `*reason` is a reason number
/// (`idle_detect_reason_name`). After a park, `idle_detect_park_inputs` lists what it waits on.
/// A NULL pointer, a policy from another header version, a call from a callback and a call on
/// an engine that panicked answer `IDLE_DETECT_STOP` with the reason `denied`.
#[no_mangle]
pub unsafe extern "C" fn idle_detect_prove(
    e: *mut IdleDetectEngine,
    p: *const IdleDetectPolicy,
    r: *const IdleDetectRegs,
    s: *const IdleDetectSnapshot,
    reason: *mut u32,
) -> u32 {
    let Some(reason) = reason.as_mut() else {
        return IDLE_DETECT_STOP;
    };
    *reason = Reason::Denied as u32;
    let (Some(p), Some(r), Some(s)) = (p.as_ref(), r.as_ref(), s.as_ref()) else {
        return IDLE_DETECT_STOP;
    };
    guard(e, IDLE_DETECT_STOP, |st| {
        st.park = (std::ptr::null(), 0);
        if !policy_ok(p) {
            return IDLE_DETECT_STOP;
        }
        match st.e.prove(&CPolicy(p), &from_c_regs(r), &from_c_snap(s)) {
            Outcome::Park(inputs) => {
                st.park = (inputs.as_ptr().cast(), inputs.len());
                IDLE_DETECT_PARK
            }
            Outcome::Retry(why) => {
                *reason = why as u32;
                IDLE_DETECT_RETRY
            }
            Outcome::Stop(why) => {
                *reason = why as u32;
                IDLE_DETECT_STOP
            }
        }
    })
}

/// The words the last park waits on, valid until the next call on `e`. Returns their count,
/// 0 if the processor is not parked.
#[no_mangle]
pub unsafe extern "C" fn idle_detect_park_inputs(
    e: *mut IdleDetectEngine,
    out: *mut *const IdleDetectInput,
) -> usize {
    let Some(out) = out.as_mut() else {
        return 0;
    };
    *out = std::ptr::null();
    guard(e, 0, |st| {
        *out = st.park.0;
        st.park.1
    })
}

/// How many of the last park's words are counters it leaves frozen: 0 if the processor is
/// not parked or the park froze none. On several processors, bound such a park.
#[no_mangle]
pub unsafe extern "C" fn idle_detect_park_counters(e: *mut IdleDetectEngine) -> usize {
    guard(e, 0, |st| {
        if st.park.1 == 0 {
            0
        } else {
            st.e.park_counters()
        }
    })
}

/// Has memory changed what the park waits on? `now` is the 8 bytes at `in->word` as a
/// little-endian `u64`. Needs no engine, so a poller thread can call it.
#[no_mangle]
pub unsafe extern "C" fn idle_detect_input_differs(i: *const IdleDetectInput, now: u64) -> u8 {
    // SAFETY: the two types have the same layout, asserted above.
    i.cast::<Input>().as_ref().is_some_and(|i| i.differs(now)) as u8
}

/// A NUL-terminated name for a reason, or NULL.
#[no_mangle]
pub extern "C" fn idle_detect_reason_name(reason: u32) -> *const c_char {
    Reason::ALL
        .get(reason as usize)
        .map_or(std::ptr::null(), |r| r.name_nul().as_ptr().cast())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn the_header_structs_have_the_sizes_its_field_lists_give() {
        assert_eq!(size_of::<IdleDetectSnapshot>(), 8 + 8 + 4 + 4);
        assert_eq!(size_of::<IdleDetectRegs>(), 34 * 8);
        assert_eq!(size_of::<IdleDetectConfig>(), 4 + 4 + 8 + 4 + 4 + 4 + 4);
        assert_eq!(size_of::<IdleDetectInput>(), 3 * 8);
    }

    #[test]
    fn an_engine_is_built_through_the_c_interface_on_a_64_kib_thread() {
        let built = std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(|| unsafe {
                let mut c = std::mem::MaybeUninit::<IdleDetectConfig>::uninit();
                idle_detect_config_default(c.as_mut_ptr());
                let e = idle_detect_engine_new(c.as_ptr());
                assert!(!e.is_null());
                idle_detect_engine_free(e);
            })
            .unwrap()
            .join();
        assert!(built.is_ok());
    }

    #[test]
    fn the_header_numbers_are_the_enums_numbers() {
        assert_eq!(IDLE_DETECT_FAULT, Reason::Fault as u32);
        assert_eq!(IDLE_DETECT_UNCACHED, Reason::Uncached as u32);
        assert_eq!(IDLE_DETECT_DEVICE, Reason::Device as u32);
        assert_eq!(IDLE_DETECT_FETCH, AccessKind::Fetch as u32);
        assert_eq!(IDLE_DETECT_LOAD, AccessKind::Load as u32);
        assert_eq!(IDLE_DETECT_STORE, AccessKind::Store as u32);
    }

    #[cfg(feature = "mutate")]
    #[test]
    fn a_panic_disables_the_engine_and_every_later_call_is_refused() {
        unsafe extern "C" fn no_word(_: *mut c_void, _: u64, _: *mut u64) -> u8 {
            0
        }
        let kernel = IdleDetectSnapshot {
            pc: 0x1000,
            kernel: 1,
            ie: 1,
            im: 0x80,
            pending: 0,
            exl: 0,
            erl: 0,
            delay_slot: 0,
            watch: 0,
            status: 0,
        };
        let policy = IdleDetectPolicy {
            abi_version: IDLE_DETECT_ABI_VERSION,
            struct_size: size_of::<IdleDetectPolicy>() as u32,
            ctx: std::ptr::null_mut(),
            translate: None,
            word: Some(no_word),
            allow_park: None,
        };
        let mut cfg = std::mem::MaybeUninit::uninit();
        unsafe {
            idle_detect_config_default(cfg.as_mut_ptr());
            let e = idle_detect_engine_new(cfg.as_ptr());
            assert_eq!(idle_detect_nominate(e, &policy, &kernel), 1);
            crate::mutate::set(Some(Mutant::PanicInGuard));
            assert_eq!(
                idle_detect_nominate(e, &policy, &kernel),
                0,
                "the panicking call"
            );
            crate::mutate::set(None);
            assert_eq!(idle_detect_nominate(e, &policy, &kernel), 0, "a later call");
            idle_detect_engine_free(e);
        }
    }

    #[test]
    fn every_reason_has_its_number_and_nul_terminated_name() {
        let mut seen = std::collections::BTreeSet::new();
        for (n, r) in Reason::ALL.iter().enumerate() {
            assert_eq!(*r as usize, n);
            let name = unsafe { CStr::from_ptr(idle_detect_reason_name(n as u32)) };
            assert_eq!(name.to_str().unwrap(), r.name());
            assert!(seen.insert(r.name()));
        }
        assert!(idle_detect_reason_name(Reason::ALL.len() as u32).is_null());
    }
}
