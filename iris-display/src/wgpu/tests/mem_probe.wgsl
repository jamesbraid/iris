// One invocation over guest memory, in whichever space mem_probe_space.wgsl
// selects: the accessors' results go to raw words from OUT on (the Rust
// side's layout), then stores edit the data bytes. The last word below
// m_size() is a sentinel nothing may write.
#include "mem_probe_space.wgsl"

const OUT: u32 = 16u;

@compute @workgroup_size(1)
fn main() {
    let n = m_size();
    // Out-of-range stores first: unguarded they clamp onto the sentinel.
    m_store32(n, 0x01020304u);
    m_store32(0xfffffffcu, 0x01020304u);
    m_store8(n + 1u, 0x55u);
    m_store8(0xffffffffu, 0x55u);
    m_store16(n + 2u, 0x5555u);
    m_store16(0xfffffffeu, 0x5555u);

    for (var i = 0u; i < 16u; i++) {
        m_put(OUT + i, m_load8(i));
    }
    for (var i = 0u; i < 8u; i++) {
        m_put(OUT + 16u + i, m_load16(2u * i));
    }
    for (var i = 0u; i < 4u; i++) {
        m_put(OUT + 24u + i, m_load32(4u * i));
    }
    m_put(OUT + 28u, m_load8(n));
    m_put(OUT + 29u, m_load16(n));
    m_put(OUT + 30u, m_load32(n));
    m_put(OUT + 31u, m_load8(0xffffffffu));
    m_put(OUT + 32u, m_load16(0xfffffffeu));
    m_put(OUT + 33u, m_load32(0xfffffffcu));

    // Scratch bytes 32..47. Bytes and halves read-modify-write in turn;
    // the values carry bits above the field, which must be dropped.
    m_store32(32u, 0xaabbccddu);
    m_store8(35u, 0x1111u);
    m_store8(37u, 0x1efu);
    m_store8(38u, 0x77u);
    m_store16(40u, 0x1beefu);
    m_store16(42u, 0x1122u);
    m_store16(46u, 0x1234u);
    m_store32(0u, 0xaabbccddu);

    // The last words, which sit in the final slice of imported memory.
    m_store32(n - 8u, 0xcafef00du);
    m_store16(n - 12u, 0x1234u);
    m_store8(n - 9u, 0x16bu);
    m_put(OUT + 34u, m_load32(n - 8u));
    m_put(OUT + 35u, m_load16(n - 12u));
    m_put(OUT + 36u, m_load8(n - 9u));
}
