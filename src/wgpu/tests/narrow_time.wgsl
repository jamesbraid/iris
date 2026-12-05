// Fill P pixels from address 0 with the same colours: 32-bit words, 16-bit
// word-owning, and 16-bit read-modify-write (neighbours race).
#include "narrow_space.wgsl"

fn colour(i: u32) -> u32 { return i * 0x9e3779b1u + 0x1234u; }
fn colour16(i: u32) -> u32 { return colour(i) & 0xffffu; }

// A dispatch too wide for one grid dimension wraps into y.
fn lane(id: vec3<u32>, n: vec3<u32>) -> u32 { return id.y * n.x * 64u + id.x; }

@compute @workgroup_size(64)
fn px32(@builtin(global_invocation_id) id: vec3<u32>, @builtin(num_workgroups) n: vec3<u32>) {
    let i = lane(id, n);
    if i < P { n_store32(i * 4u, colour(i)); }
}

@compute @workgroup_size(64)
fn px16_words(@builtin(global_invocation_id) id: vec3<u32>, @builtin(num_workgroups) n: vec3<u32>) {
    let i = lane(id, n);
    if i < P / 2u { n_store16x2(i * 4u, 3u, colour16(2u * i), colour16(2u * i + 1u)); }
}

@compute @workgroup_size(64)
fn px16_rmw(@builtin(global_invocation_id) id: vec3<u32>, @builtin(num_workgroups) n: vec3<u32>) {
    let i = lane(id, n);
    if i < P { n_store16(i * 2u, colour16(i)); }
}

@compute @workgroup_size(1)
fn launch_only() {}
