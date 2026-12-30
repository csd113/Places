
fn caustic_contains(node: CausticNode, point: vec2<f32>) -> bool {
    if (any(point < node.min.xz) || any(point > node.max.xz)) { return false; }
    let centre = (node.min.xz + node.max.xz) * 0.5;
    return node.max.w <= 0.0 || distance(point, centre) < node.max.w;
}

// Last-authored overlap precedence also applies to dark water bodies.
fn caustic_volume(position: vec3<f32>, geometric_normal: vec3<f32>) -> u32 {
    if (caustics.count == 0u || geometric_normal.y <= 0.5) { return 0u; }
    var cursor = 0u;
    var priority = 0u;
    var selected = 0u;
    while (cursor < caustics.count) {
        let node = caustics.nodes[cursor];
        if (node.links.y <= priority || any(position < node.min.xyz) || any(position > node.max.xyz)) {
            cursor = node.links.x;
        } else if (node.links.z == 0u) {
            cursor += 1u;
        } else {
            if (caustic_contains(node, position.xz)) { priority = node.links.z; selected = cursor + 1u; }
            cursor = node.links.x;
        }
    }
    // Resolve overlap priority first. At the surface the depth fade is
    // exactly zero, so no lamp needs an entry point or a mask sample.
    if selected!=0u {
        let body = caustics.nodes[selected-1u];
        if body.min.w-position.y<=0.01 || body.params.x<=0.0 {return 0u;}
    }
    return selected;
}

// The stored linear mask supplies the bands; source radiance supplies every RGB
// channel. Mean subtraction redistributes only that source energy. Authored
// tint multiplies it, so a red source cannot acquire blue from a blue tint.
fn caustic_modulation(position: vec3<f32>, selected: u32, dx: vec2<f32>, dy: vec2<f32>, supported: vec3<f32>) -> vec3<f32> {
    if selected == 0u { return vec3<f32>(0.0); }
    let node = caustics.nodes[selected - 1u];
    let depth = node.min.w - position.y;
    if (all(supported <= vec3<f32>(0.0))) { return vec3<f32>(0.0); }
    let edge_box = min(position.xz - node.min.xz, node.max.xz - position.xz);
    var edge = min(edge_box.x, edge_box.y);
    if (node.max.w > 0.0) { edge = node.max.w - distance(position.xz, (node.min.xz + node.max.xz) * 0.5); }
    let fade = smoothstep(0.01, 0.12, depth) * exp(-0.22 * depth) * smoothstep(0.0, 0.06, edge);
    // Surface and receiver patterns share fluid advection, retaining their
    // independent light eligibility, tint, speed and strength.
    let uv = (position.xz - node.motion.zw * caustics.seconds) * 0.45;
    let t = caustics.seconds * node.tint_speed.w + node.params.y;
    let rotate = mat2x2<f32>(0.8, 0.6, -0.6, 0.8);
    let a = textureSampleGrad(caustic_texture, caustic_sampler, uv + vec2<f32>(0.013, 0.009) * t, dx, dy).r;
    let b = textureSampleGrad(caustic_texture, caustic_sampler, rotate * uv * 1.13 + vec2<f32>(-0.008, 0.011) * t, rotate * dx * 1.13, rotate * dy * 1.13).r;
    let modulation = (0.5 * (a + b) / max(caustics.mean, 0.001) - 1.0) * node.params.x * fade;
    return supported * node.tint_speed.rgb * modulation;
}
