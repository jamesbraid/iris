// The flat board's plane in imported memory, as host-layout words.
#include "mem_imported.wgsl"

fn vram_load(i: u32) -> u32 {
    return imp_word(i * 4u);
}

fn vram_store(i: u32, v: u32) {
    imp_set_word(i * 4u, v);
}
