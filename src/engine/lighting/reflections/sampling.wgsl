// Common lookup for opaque, transparent and refracting receivers.
fn local_radiance(point: vec3<f32>, reflected: vec3<f32>, roughness: f32,
                  a: vec4<f32>, b: vec4<f32>) -> vec3<f32> {
    // Weight by distance to the receiving surface, independent of camera
    // motion. The inactive cube always has zero confidence.
    let da = point - a.xyz;
    let db = point - b.xyz;
    let inv = 1.0 / (vec2<f32>(1.0) + vec2<f32>(dot(da, da), dot(db, db)));
    let weights = vec2<f32>(a.w, b.w) * inv * inv;
    let level = reflection_probe_mip(roughness, f32(textureNumLevels(probe_map) - 1u));
    let first = textureSampleLevel(probe_map, reflection_sampler, reflected, level).rgb;
    let second = textureSampleLevel(probe_other, reflection_sampler, reflected, level).rgb;
    let fraction = weights.y / max(weights.x + weights.y, 1e-15);
    return mix(first, second, fraction) * max(a.w, b.w);
}
