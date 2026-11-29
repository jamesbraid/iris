// The probe's accessors over imported memory. m_put writes raw word i.
#include "mem_imported.wgsl"

fn m_size() -> u32 { return MEM_BYTES; }
fn m_put(i: u32, v: u32) { imp_set_word(i * 4u, v); }
fn m_load8(a: u32) -> u32 { return imp_load8(a); }
fn m_load16(a: u32) -> u32 { return imp_load16(a); }
fn m_load32(a: u32) -> u32 { return imp_load32(a); }
fn m_store8(a: u32, v: u32) { imp_store8(a, v); }
fn m_store16(a: u32, v: u32) { imp_store16(a, v); }
fn m_store32(a: u32, v: u32) { imp_store32(a, v); }
