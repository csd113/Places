// Surface optics for the world shader. Authored motion and the current ripple
// buffer are supplied by the renderer's water and caustics bindings.

fn water_fresnel(normal: vec3<f32>, view: vec3<f32>) -> f32 {
    let rim = 1.0 - clamp(abs(dot(normal, view)), 0.0, 1.0);
    let squared = rim * rim;
    return 0.02037 + 0.97963 * squared * squared * rim;
}

fn water_local_slope(position: vec3<f32>, priority: u32) -> vec2<f32> {
    var slope = vec2<f32>(0.0);
    if (!water_blend_pass) { return slope; }
    for (var index = 0u; index < min(u32(water_presentation.controls.z), 8u); index += 1u) {
        let ripple = water_presentation.ripples[index];
        if (ripple.profile.w != f32(priority) || ripple.profile.x <= 0.0) { continue; }
        // CPU-prepared squared annulus bounds reject distant/interior pixels
        // before sqrt, trigonometry or exponentials. Priority uniquely selects
        // the authored water plane; it cannot spill onto another volume.
        let delta = position.xz - ripple.origin_bounds.xy;
        let squared = dot(delta, delta);
        if (squared < ripple.origin_bounds.z || squared > ripple.origin_bounds.w) { continue; }
        let radius = sqrt(squared);
        if (radius < 0.01) { continue; }
        let distance = radius - ripple.profile.y;
        let band = distance * ripple.profile.z;
        if (abs(band) > 3.0) { continue; }
        let envelope = exp(-band * band) * ripple.profile.x;
        slope += delta / radius * cos(distance * 19.0) * envelope;
    }
    return clamp(slope, vec2<f32>(-0.16), vec2<f32>(0.16));
}

// Analytic wave slopes perturb the surface frame; the normal texture remains
// the authored PNG sampled by the material shader.
fn water_wave_slope(position: vec2<f32>, motion: vec4<f32>, seconds: f32) -> vec2<f32> {
    let point = position - motion.zw * seconds;
    let phase = seconds * motion.x;
    let a = dot(point, vec2<f32>(2.8, 1.1)) - phase * 1.7;
    let b = dot(point, vec2<f32>(-1.3, 3.2)) - phase * 1.1;
    return (vec2<f32>(2.8, 1.1) * cos(a) + vec2<f32>(-1.3, 3.2) * cos(b) * 0.45) * motion.y * 0.07;
}

// A straight-alpha blend transmits the already sorted background once.
// Keep colour-dependent scattering and reduce transmission to its luminance.
// The reflected radiance already includes Fresnel and the material strength.
fn water_body(scatter: vec3<f32>, reflection: vec3<f32>, reflectance: vec3<f32>, thickness: f32,
              opacity: f32, absorption: f32) -> vec4<f32> {
    let extinction = (vec3<f32>(0.32, 0.095, 0.055) * (0.35 + opacity) + vec3<f32>(absorption)) * thickness;
    let transmission = exp(-extinction);
    let body = vec3<f32>(1.0) - reflectance;
    let coverage = clamp(1.0 - dot(transmission * body, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.001, 1.0);
    let diffuse = max(scatter, vec3<f32>(0.0)) * (vec3<f32>(1.0) - transmission) * body * 0.82;
    return vec4<f32>((diffuse + reflection) / coverage, coverage);
}
