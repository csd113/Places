// Only composed into the diagnostic feature. Reuse the exact main-pass
// evaluations, including two-sided normals, masks, and active circuit state.
fn visual_hdr(value: vec3<f32>) -> vec3<f32> {
    let energy = max(value, vec3<f32>(0.0));
    return energy / (vec3<f32>(1.0) + energy);
}

fn visual_clusters(position: vec3<f32>) -> vec3<f32> {
    let grid = live_lights.grid;
    if grid.w == 0u { return vec3<f32>(0.0); }
    let offset = cluster_offset(position, grid);
    var count = live_lights.counts.y - live_lights.counts.x;
    for (var word = 0u; word < grid.w; word++) {
        count += countOneBits(cluster_bits[offset + word]);
    }
    return mix(vec3<f32>(0.0,0.0,0.18), vec3<f32>(1.0,0.85,0.0), saturate(f32(count)/16.0));
}

fn visual_diagnostic_color(in: VsOut, base: vec3<f32>, normal: vec3<f32>,
    direct: Direct, indirect: Indirect, emission: vec3<f32>, fluorescence: vec3<f32>,
    focused: vec3<f32>, mode: u32) -> vec3<f32> {
    // Numeric values should read as the same bytes after the presentation
    // transfer. Albedo is linear colour and uses ordinary display encoding.
    var value: vec3<f32>;
    switch mode {
        case 1u: { return base; }
        case 2u: { value = unit_direction_or_zero(in.world_normal) * 0.5 + 0.5; }
        case 3u: { value = normal * 0.5 + 0.5; }
        case 4u: { value = visual_hdr(direct.diffuse); }
        case 5u: { value = visual_hdr(indirect.energy); }
        case 6u: { value = vec3<f32>(direct.visibility.x / max(0.0001, direct.visibility.y)); }
        case 7u: { value = vec3<f32>(material.roughness); }
        case 8u: { value = vec3<f32>(in.clip.z); }
        case 9u: { value = vec3<f32>(saturate(length(camera.position - in.world_position) / 100.0)); }
        case 10u: { value = vec3<f32>(1.0 - saturate(indirect.valid), saturate(indirect.valid), saturate(indirect.weight)); }
        case 11u: { value = vec3<f32>(saturate(indirect.age / 32.0), saturate(1.0 - indirect.age / 16.0), 0.0); }
        case 12u: { value = vec3<f32>(saturate(indirect.failures * 64.0), 0.0, 0.0); }
        case 13u: { value = visual_hdr(direct.specular); }
        case 14u: { value = visual_hdr(emission); }
        case 15u: { value = visual_hdr(fluorescence); }
        case 16u: { value = saturate(focused * 4.0 + 0.5); }
        case 20u: { value = visual_clusters(in.world_position); }
        default: { value = vec3<f32>(1.0, 0.0, 1.0); }
    }
    return srgb_to_linear(value);
}
