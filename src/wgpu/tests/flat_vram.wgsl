// The flat board's plane as a plain u32 array.
@group(2) @binding(0) var<storage, read_write> vram: array<u32>;

fn vram_load(i: u32) -> u32 {
    return vram[i];
}

fn vram_store(i: u32, v: u32) {
    vram[i] = v;
}
