// Guest RAM imported as a binding array of storage buffers, one per slice.
// Needs MEM_IMPORTED_GROUP, MEM_IMPORTED_BINDING, MEM_SLICE_SHIFT,
// MEM_SLICES and MEM_BYTES. Every store is one plain whole-word store; the
// caller guarantees nothing else writes that word meanwhile. An address
// at or past MEM_BYTES reads 0 and writes nothing.

enable wgpu_binding_array;

#include "mem.wgsl"

struct MemSlice {
    w: array<u32>,
}

@group(MEM_IMPORTED_GROUP) @binding(MEM_IMPORTED_BINDING)
var<storage, read_write> imported: binding_array<MemSlice, MEM_SLICES>;

// Host-layout word holding guest address a.
fn imp_word(a: u32) -> u32 {
    if a >= MEM_BYTES {
        return 0u;
    }
    return imported[a >> MEM_SLICE_SHIFT].w[(a & ((1u << MEM_SLICE_SHIFT) - 1u)) >> 2u];
}

fn imp_set_word(a: u32, w: u32) {
    if a >= MEM_BYTES {
        return;
    }
    imported[a >> MEM_SLICE_SHIFT].w[(a & ((1u << MEM_SLICE_SHIFT) - 1u)) >> 2u] = w;
}

fn imp_load8(a: u32) -> u32 {
    return mem_extract8(imp_word(a), a);
}

fn imp_load16(a: u32) -> u32 {
    return mem_extract16(imp_word(a), a);
}

fn imp_load32(a: u32) -> u32 {
    return mem_word_to_guest32(imp_word(a));
}

fn imp_store32(a: u32, v: u32) {
    imp_set_word(a, mem_guest32_to_word(v));
}

fn imp_store8(a: u32, v: u32) {
    imp_set_word(a, mem_merge8(imp_word(a), a, v));
}

fn imp_store16(a: u32, v: u32) {
    imp_set_word(a, mem_merge16(imp_word(a), a, v));
}
