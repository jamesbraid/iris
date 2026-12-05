#include "mem_imported.wgsl"

// Word i takes mask i. The values carry bits above the lane, which must be dropped.
@compute @workgroup_size(16)
fn masks16(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < 8u { imp_store16x2(id.x * 4u, id.x, 0x51122u, 0x73344u); }
}

@compute @workgroup_size(16)
fn masks8(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < 16u { imp_store8x4(id.x * 4u, id.x, vec4<u32>(0x111u, 0x222u, 0x333u, 0x444u)); }
}
