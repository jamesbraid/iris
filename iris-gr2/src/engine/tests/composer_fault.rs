//! A panic in the composer's compose faults the engine and answers Err. Alone in its binary: the
//! injection point is process-wide, and any other composer would take it.

use crate::engine::support;

use std::sync::Mutex;

use sgi_engine::ffi::{iris_engine_free, IRIS_ENGINE_FAULT, IRIS_ENGINE_OK};
use sgi_engine::inject::{arm, Point};
use sgi_engine::BoardEngine;
use crate::variant::Gr2Variant;
use crate::engine::ffi::*;
use crate::engine::support::*;

/// The tests arm one process-wide point, so they run one at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

#[test]
fn a_panic_in_the_compose_faults_the_engine() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let rig = Rig::new(Gr2Variant::Xz);
    let mut c = rig.e.composer();
    let mut shown = vec![0; 1280 * 1024];
    c.scanout_rows(0, 1, &mut shown).unwrap();
    arm(Point::Frame);
    assert!(c.scanout_rows(0, 1, &mut shown).is_err());
    assert!(rig.e.fault().is_some_and(|f| f.contains("panic in the CPU compose")), "{:?}", rig.e.fault());
    assert!(c.take_damage().is_err(), "a faulted engine");
    assert!(c.scanout_rows(0, 1, &mut shown).is_err());
}

/// A panic inside a composer entry answers FAULT through the C ABI: it does not unwind into the caller.
#[test]
fn a_panic_in_a_c_composer_entry_answers_fault_and_faults_the_engine() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (mut runs, mut n) = ([0u32; 8], 0usize);
    let (mut w, mut hgt) = (0u32, 0u32);
    let mut px = vec![0u32; 1280 * 1024];
    let h = cabi::new();
    let c = unsafe { sgi_gr2_composer_new(h) };
    assert_eq!(unsafe { sgi_gr2_composer_take_damage(c, runs.as_mut_ptr(), 4, &mut n) }, IRIS_ENGINE_OK);
    arm(Point::Frame);
    assert_eq!(unsafe { sgi_gr2_composer_take_damage(c, runs.as_mut_ptr(), 4, &mut n) }, IRIS_ENGINE_FAULT);
    assert_eq!(unsafe { sgi_gr2_composer_scanout_rows(c, 0, 1, px.as_mut_ptr(), px.len(), &mut w, &mut hgt) }, IRIS_ENGINE_FAULT, "a faulted engine");
    unsafe { sgi_gr2_composer_free(c) };
    unsafe { iris_engine_free(h) };

    let h = cabi::new();
    let c = unsafe { sgi_gr2_composer_new(h) };
    arm(Point::Frame);
    assert_eq!(unsafe { sgi_gr2_composer_scanout_rows(c, 0, 1, px.as_mut_ptr(), px.len(), &mut w, &mut hgt) }, IRIS_ENGINE_FAULT);
    assert_eq!(unsafe { sgi_gr2_composer_take_damage(c, runs.as_mut_ptr(), 4, &mut n) }, IRIS_ENGINE_FAULT, "a faulted engine");
    unsafe { sgi_gr2_composer_free(c) };
    unsafe { iris_engine_free(h) };
}
