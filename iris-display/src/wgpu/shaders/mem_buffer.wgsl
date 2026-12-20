// The same accessors over a plain word buffer (a pool or scratch space).
// Needs MEM_BUFFER_GROUP and MEM_BUFFER_BINDING. An address past the end
// of the buffer reads 0 and writes nothing.

#include "mem.wgsl"

@group(MEM_BUFFER_GROUP) @binding(MEM_BUFFER_BINDING)
var<storage, read_write> membuf: array<u32>;

fn buf_word(a: u32) -> u32 {
    if (a >> 2u) >= arrayLength(&membuf) {
        return 0u;
    }
    return membuf[a >> 2u];
}

fn buf_set_word(a: u32, w: u32) {
    if (a >> 2u) >= arrayLength(&membuf) {
        return;
    }
    membuf[a >> 2u] = w;
}

fn buf_load8(a: u32) -> u32 {
    return mem_extract8(buf_word(a), a);
}

fn buf_load16(a: u32) -> u32 {
    return mem_extract16(buf_word(a), a);
}

fn buf_load32(a: u32) -> u32 {
    return mem_word_to_guest32(buf_word(a));
}

fn buf_store32(a: u32, v: u32) {
    buf_set_word(a, mem_guest32_to_word(v));
}

fn buf_store8(a: u32, v: u32) {
    buf_set_word(a, mem_merge8(buf_word(a), a, v));
}

fn buf_store16(a: u32, v: u32) {
    buf_set_word(a, mem_merge16(buf_word(a), a, v));
}
