// The renderer specializes displacement to zero outside static world blending.
// Both display-pixel limits determine the CPU copy margin.
override ribbed_glass_displacement_pixels: f32 = 0.0;
override ribbed_glass_frost_radius_pixels: f32 = 0.0;

@group(0) @binding(2) var refraction_opaque_color: texture_2d<f32>;
@group(0) @binding(3) var refraction_opaque_depth: texture_depth_2d;

fn refraction_unproject(pixel: vec2<i32>, depth: f32) -> vec3<f32> {
    let size = vec2<f32>(textureDimensions(refraction_opaque_depth));
    let uv = (vec2<f32>(pixel) + 0.5) / size;
    let point = water_presentation.inverse_view_projection * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    return point.xyz / point.w;
}

fn glass_sample_behind_pane(coordinate: vec2<f32>, size: vec2<i32>, plane_point: vec3<f32>, normal: vec3<f32>) -> bool {
    let low = vec2<i32>(floor(coordinate));
    if (any(low < vec2<i32>(0)) || any(low + vec2<i32>(1) >= size)) {
        return false;
    }
    for (var corner = 0u; corner < 4u; corner += 1u) {
        let candidate = low + vec2<i32>(i32(corner & 1u), i32(corner >> 1u));
        let depth = textureLoad(refraction_opaque_depth, candidate, 0);
        // Guard all four bilinear texels in the pane's frame, including at
        // glancing angles where screen-space depth ordering is insufficient.
        if (depth < 1.0) {
            let hit = refraction_unproject(candidate, depth);
            if (dot(hit - plane_point, normal) >= -0.045) {
                return false;
            }
        }
    }
    return true;
}

fn glass_sample_color(coordinate: vec2<f32>, size: vec2<i32>) -> vec3<f32> {
    return textureSampleLevel(refraction_opaque_color, reflection_sampler, (coordinate + 0.5) / vec2<f32>(size), 0.0).rgb;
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

    let size = vec2<i32>(textureDimensions(refraction_opaque_depth));
    let pixel = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), size - vec2<i32>(1));
    let coordinate = vec2<f32>(pixel) + offset;
    if (!glass_sample_behind_pane(coordinate, size, in.world_position, normal)) {
        return vec4<f32>(surface, coverage);
    }
    let center = glass_sample_color(coordinate, size);
    let radius = ribbed_glass_frost_radius_pixels * water_presentation.controls.xw;
    var background = center;
    // Keep the main ray dominant. Occluders and the viewport edge can reject
    // individual frost taps, which then contribute the valid center color.
    for (var tap = 0u; tap < 4u; tap += 1u) {
        let direction = vec2<f32>(f32(tap & 1u), f32(tap >> 1u)) * 2.0 - 1.0;
        let neighbor = coordinate + direction * radius;
        if (glass_sample_behind_pane(neighbor, size, in.world_position, normal)) {
            background += (glass_sample_color(neighbor, size) - center) * 0.125;
        }
    }
    let original = textureLoad(refraction_opaque_color, pixel, 0).rgb;
    // Correct the opaque background inside the usual straight-alpha blend.
    // Already-sorted transparent draws keep their ordinary contribution.
    return vec4<f32>(surface + (background - original) * ((1.0 - coverage) / coverage), coverage);
}
