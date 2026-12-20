// The same stores over a plain buffer in video memory. n_store16x2 takes a full mask only.
#include "mem_buffer.wgsl"

fn n_store32(a: u32, v: u32) { buf_store32(a, v); }
fn n_store16(a: u32, v: u32) { buf_store16(a, v); }
fn n_store16x2(a: u32, m: u32, v0: u32, v1: u32) { buf_set_word(a, mem_merge16x2(0u, m, v0, v1)); }
