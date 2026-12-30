// Classification is restricted to static blended floors. Specialize every
// water branch out of opaque/cutout shading, avoiding its register cost there.
override water_blend_pass: bool = false;

// Water presentation inputs are private to this pipeline's camera binding.
// Reflections/Low retain disabled snapshots and the ordinary blend fallback.
struct WaterRipple { origin_bounds: vec4<f32>, profile: vec4<f32> };
struct WaterPresentation {
    inverse_view_projection: mat4x4<f32>,
    // Glass scene-to-drawable pixel ratio in x/w; water enable and ripple count in y/z.
    controls: vec4<f32>,
    ripples: array<WaterRipple, 8>,
};
@group(0) @binding(1) var<uniform> water_presentation: WaterPresentation;
// Reject the complete bilinear footprint when a foreground silhouette or a
// view-frame edge intrudes. The fallback is the original pixel, never clamped
// foreground imagery dragged across water. Opaque depth stays immutable.
fn water_safe_sample(pixel: vec2<i32>, offset: vec2<f32>, fragment_depth: f32, surface_y: f32, above: bool, original: vec3<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(refraction_opaque_depth));
    let coordinate = vec2<f32>(pixel) + offset;
    let low = vec2<i32>(floor(coordinate));
    if (any(low < vec2<i32>(1)) || any(low + vec2<i32>(2) >= size)) { return original; }
    // Gather exactly the four neighbours of the bilinear footprint.
    // Centre it between texels and put the depths in row-major order.
    let depths = textureGather(refraction_opaque_depth, reflection_sampler,
        (vec2<f32>(low) + 1.0) / vec2<f32>(size)).wzxy;
    if any(depths <= vec4<f32>(fragment_depth + 0.00002)) { return original; }
    if above {
        for (var corner = 0u; corner < 4u; corner++) {
            let step = vec2<i32>(i32(corner & 1u), i32(corner >> 1u));
            let depth = depths[corner];
            if depth < 0.99999 && refraction_unproject(low + step, depth).y > surface_y + 0.005 { return original; }
        }
    }
    // Reuse the renderer's immutable clamped-linear sampler. Guard every depth
    // texel first, then let fixed-function filtering do the same bilinear read.
    return textureSampleLevel(refraction_opaque_color, reflection_sampler,
        (coordinate + 0.5) / vec2<f32>(size), 0.0).rgb;
}

fn water_composite(in: VsOut, normal: vec3<f32>, view: vec3<f32>, scatter: vec3<f32>, reflection: vec3<f32>, alpha: f32, facing: f32, selected: u32) -> vec4<f32> {
    if (selected == 0u || alpha <= 0.0) { return vec4<f32>(scatter + reflection, alpha); }
    let node = caustics.nodes[selected - 1u];
    let size = vec2<i32>(textureDimensions(refraction_opaque_depth));
    let pixel = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), size - vec2<i32>(1));
    let depth = textureLoad(refraction_opaque_depth, pixel, 0);
    let above = camera.position.y >= node.min.w;
    var thickness = min(distance(in.world_position, camera.position), 12.0);
    if (above) {
        thickness = min((node.min.w - node.min.y) / max(abs(view.y), 0.12), 12.0);
        if (depth < 0.99999 && depth > in.clip.z) {
            let hit = refraction_unproject(pixel, depth);
            thickness = min(distance(hit, in.world_position), thickness);
        }
    }
    let contact = smoothstep(0.0, 0.055, thickness);
    let reflection_mix = water_reflection_strength(material.reflection_strength) * facing * contact;
    // Project the horizontal perturbation into this camera's screen frame;
    // turning the view must not rotate refraction in world-X/Z screen axes.
    let right = normalize(vec3<f32>(camera.view_projection[0].x, camera.view_projection[1].x, camera.view_projection[2].x));
    let up = normalize(vec3<f32>(camera.view_projection[0].y, camera.view_projection[1].y, camera.view_projection[2].y));
    let slope = vec3<f32>(normal.x, 0.0, normal.z);
    let displacement = vec2<f32>(dot(slope, right), -dot(slope, up)) * (6.0 + 21.0 * min(thickness, 1.0));
    let offset = clamp(displacement, vec2<f32>(-3.0), vec2<f32>(3.0)) * contact;
    let original = textureLoad(refraction_opaque_color, pixel, 0).rgb;
    let background = water_safe_sample(pixel, offset, in.clip.z, node.min.w, above, original);
    let optics = water_body(background, scatter, thickness, node.params.w, node.params.z);
    let meniscus = 1.0 - 0.035 * (1.0 - smoothstep(0.025, 0.12, thickness));
    let composite = mix(original, optics.radiance * (vec3<f32>(1.0) - reflection_mix) * meniscus + reflection * contact, contact);
    // Compensated straight-alpha keeps already sorted transparent subjects
    // behind water contributing through its remaining transmission. With an
    // opaque backdrop the blend exactly reconstructs the refracted composite.
    let transmission = optics.transmission;
    let coverage = clamp(1.0 - min(min(transmission.r, transmission.g), transmission.b) * (1.0 - facing), 0.05, 1.0) * contact;
    if (coverage < 0.0001) { return vec4<f32>(0.0); }
    return vec4<f32>((composite - original * (1.0 - coverage)) / coverage, coverage);
}
