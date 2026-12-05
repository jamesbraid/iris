// The timing kernels' stores over imported memory.
#include "mem_imported.wgsl"

fn n_store32(a: u32, v: u32) { imp_store32(a, v); }
fn n_store16(a: u32, v: u32) { imp_store16(a, v); }
fn n_store16x2(a: u32, m: u32, v0: u32, v1: u32) { imp_store16x2(a, m, v0, v1); }
