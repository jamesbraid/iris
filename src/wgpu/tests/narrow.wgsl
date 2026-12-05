// One invocation per word of a pixel rectangle stores the lanes inside it. The
// Rust side defines BASE (pixel 0,0), STRIDE (bytes, multiple of 4), X0..X1,
// Y0..Y1 and WN (words a row touches).
#include "mem_imported.wgsl"

fn px16(x: u32, y: u32) -> u32 { return (x * 0x9e37u + y * 0x7f4bu + 0x1234u) & 0xffffu; }
fn px8(x: u32, y: u32) -> u32 { return ((x * 0x9e37u + y * 0x7f4bu + 0x12u) >> 3u) & 0xffu; }

// The address of the word and the rectangle row this invocation owns.
struct Owned { wa: u32, y: u32, row: u32, live: bool }

fn owned(i: u32, size: u32) -> Owned {
    let line = i / WN;
    let y = Y0 + line;
    let row = BASE + y * STRIDE;
    let wa = (((row + size * X0) >> 2u) + i % WN) << 2u;
    return Owned(wa, y, row, line < Y1 - Y0);
}

@compute @workgroup_size(64)
fn rect16(@builtin(global_invocation_id) id: vec3<u32>) {
    let o = owned(id.x, 2u);
    if !o.live { return; }
    var mask = 0u;
    var v = vec2<u32>(0u);
    for (var k = 0u; k < 2u; k++) {
        let x = (i32(o.wa + 2u * k) - i32(o.row)) / 2;
        if x >= i32(X0) && x < i32(X1) {
            mask |= 1u << k;
            v[k] = px16(u32(x), o.y);
        }
    }
    imp_store16x2(o.wa, mask, v.x, v.y);
}

@compute @workgroup_size(64)
fn rect8(@builtin(global_invocation_id) id: vec3<u32>) {
    let o = owned(id.x, 1u);
    if !o.live { return; }
    var mask = 0u;
    var v = vec4<u32>(0u);
    for (var k = 0u; k < 4u; k++) {
        let x = i32(o.wa + k) - i32(o.row);
        if x >= i32(X0) && x < i32(X1) {
            mask |= 1u << k;
            v[k] = px8(u32(x), o.y);
        }
    }
    imp_store8x4(o.wa, mask, v);
}
