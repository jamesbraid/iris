// The probe's accessors over a plain word buffer. m_put writes raw word i.
#include "mem_buffer.wgsl"

fn m_size() -> u32 { return arrayLength(&membuf) * 4u; }
fn m_put(i: u32, v: u32) { membuf[i] = v; }
fn m_load8(a: u32) -> u32 { return buf_load8(a); }
fn m_load16(a: u32) -> u32 { return buf_load16(a); }
fn m_load32(a: u32) -> u32 { return buf_load32(a); }
fn m_store8(a: u32, v: u32) { buf_store8(a, v); }
fn m_store16(a: u32, v: u32) { buf_store16(a, v); }
fn m_store32(a: u32, v: u32) { buf_store32(a, v); }
