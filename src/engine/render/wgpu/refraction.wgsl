// The renderer specializes this to zero outside static world blending. The
// same pixel limit determines the CPU copy margin.
override ribbed_glass_displacement_pixels: f32 = 0.0;

@group(0) @binding(2) var refraction_opaque_color: texture_2d<f32>;
@group(0) @binding(3) var refraction_opaque_depth: texture_depth_2d;

fn refraction_unproject(pixel: vec2<i32>, depth: f32) -> vec3<f32> {
    let size = vec2<f32>(textureDimensions(refraction_opaque_depth));
    let uv = (vec2<f32>(pixel) + 0.5) / size;
    let point = water_presentation.inverse_view_projection * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    return point.xyz / point.w;
}

fn ribbed_glass_composite(in: VsOut, plane_normal: vec3<f32>, view: vec3<f32>, surface: vec3<f32>, alpha: f32, rib: f32, footprint: f32) -> vec4<f32> {
    if (alpha <= 0.0001) { return vec4<f32>(surface, alpha); }

    let normal = select(-plane_normal, plane_normal, dot(plane_normal, view) >= 0.0);
    let facing = abs(dot(normal, view));
    let detail = 1.0 - smoothstep(0.18, 0.55, footprint);
    let slope = sin(rib * 6.2831853) * detail;

    // The corrugation varies vertically in metres and bends rays along its
    // slope. Project the bend with this view, including at oblique angles.
    let bend = vec3<f32>(0.0, 1.0, 0.0) - normal * (0.32 * view.y);
    let right = normalize(vec3<f32>(camera.view_projection[0].x, camera.view_projection[1].x, camera.view_projection[2].x));
    let up = normalize(vec3<f32>(camera.view_projection[0].y, camera.view_projection[1].y, camera.view_projection[2].y));
    let limit = ribbed_glass_displacement_pixels * water_presentation.controls.xw;
    let offset = clamp(vec2<f32>(dot(bend, right), -dot(bend, up)) * (limit * slope * sqrt(facing)),
        -limit, limit);
    let coverage = min(alpha * (1.0 + 0.10 * cos(rib * 6.2831853) * detail), 1.0);
    if (dot(offset, offset) < 0.04) { return vec4<f32>(surface, coverage); }

    let size = vec2<i32>(textureDimensions(refraction_opaque_depth));
    let pixel = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), size - vec2<i32>(1));
    let coordinate = vec2<f32>(pixel) + offset;
    let low = vec2<i32>(floor(coordinate));
    if (any(low < vec2<i32>(0)) || any(low + vec2<i32>(1) >= size)) {
        return vec4<f32>(surface, coverage);
    }
    for (var corner = 0u; corner < 4u; corner += 1u) {
        let candidate = low + vec2<i32>(i32(corner & 1u), i32(corner >> 1u));
        let depth = textureLoad(refraction_opaque_depth, candidate, 0);
        // Inspect all four filter taps in the pane's own frame. Comparing
        // against the current screen pixel's depth fails at glancing angles.
        if (depth < 1.0) {
            let hit = refraction_unproject(candidate, depth);
            if (dot(hit - in.world_position, normal) >= -0.045) {
                return vec4<f32>(surface, coverage);
            }
        }
    }
    let background = textureSampleLevel(refraction_opaque_color, reflection_sampler,
        (coordinate + 0.5) / vec2<f32>(size), 0.0).rgb;
    let original = textureLoad(refraction_opaque_color, pixel, 0).rgb;
    // Correct the opaque background inside the usual straight-alpha blend.
    // Already-sorted transparent draws keep their ordinary contribution.
    return vec4<f32>(surface + (background - original) * ((1.0 - coverage) / coverage), coverage);
}
