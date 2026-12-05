// Guest byte order on host words. RAM is a byte array in guest address
// order and a host word holds bytes a&~3..a|3 little-endian, so a big
// endian guest value is a byte swap away. MEM_BIG_ENDIAN (0 or 1) arrives
// as a define. No buffer here: the accessors are in mem_imported.wgsl and
// mem_buffer.wgsl. Alignment is not checked: a misaligned 32-bit access
// uses the word holding the address, a 16-bit one the half.

fn mem_bswap32(v: u32) -> u32 {
    return (v << 24u) | ((v & 0xff00u) << 8u) | ((v >> 8u) & 0xff00u) | (v >> 24u);
}

// A whole word, host layout to the guest's 32-bit value and back.
fn mem_word_to_guest32(w: u32) -> u32 {
    return select(w, mem_bswap32(w), MEM_BIG_ENDIAN != 0u);
}

fn mem_guest32_to_word(v: u32) -> u32 {
    return select(v, mem_bswap32(v), MEM_BIG_ENDIAN != 0u);
}

// The byte or half at guest address a, from the host word w that holds it.
fn mem_extract8(w: u32, a: u32) -> u32 {
    return (w >> ((a & 3u) * 8u)) & 0xffu;
}

fn mem_extract16(w: u32, a: u32) -> u32 {
    let h = (w >> ((a & 2u) * 8u)) & 0xffffu;
    return select(h, ((h & 0xffu) << 8u) | (h >> 8u), MEM_BIG_ENDIAN != 0u);
}

// w with the byte or half at a replaced by the low 8 or 16 bits of the
// guest value v.
fn mem_merge8(w: u32, a: u32, v: u32) -> u32 {
    let s = (a & 3u) * 8u;
    return (w & ~(0xffu << s)) | ((v & 0xffu) << s);
}

fn mem_merge16(w: u32, a: u32, v: u32) -> u32 {
    let s = (a & 2u) * 8u;
    let h = v & 0xffffu;
    let f = select(h, ((h & 0xffu) << 8u) | (h >> 8u), MEM_BIG_ENDIAN != 0u);
    return (w & ~(0xffffu << s)) | (f << s);
}

// Merges into a word one invocation owns: bit k of mask selects lane k in
// address order (halves or bytes), values are the guest's.
fn mem_merge16x2(w: u32, mask: u32, v0: u32, v1: u32) -> u32 {
    let r = select(w, mem_merge16(w, 0u, v0), (mask & 1u) != 0u);
    return select(r, mem_merge16(r, 2u, v1), (mask & 2u) != 0u);
}

fn mem_merge8x4(w: u32, mask: u32, v: vec4<u32>) -> u32 {
    var r = w;
    r = select(r, mem_merge8(r, 0u, v.x), (mask & 1u) != 0u);
    r = select(r, mem_merge8(r, 1u, v.y), (mask & 2u) != 0u);
    r = select(r, mem_merge8(r, 2u, v.z), (mask & 4u) != 0u);
    return select(r, mem_merge8(r, 3u, v.w), (mask & 8u) != 0u);
}
