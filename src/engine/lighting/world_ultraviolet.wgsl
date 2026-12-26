
// Local excitation of authored pigment. This does not feed emission or transport.
fn ultraviolet_response(in: VsOut, excitation: f32, base: vec3<f32>) -> vec3<f32> {
    if (material.uv_response <= 0.0) { return vec3<f32>(0.0); }
    var mask = vec3<f32>(1.0);
    if (material.uv_mask_enabled > 0.5) { mask = textureSample(uv_texture, uv_sampler, in.uv).rgb; }
    return base * mask * material.uv_response * clamp(excitation, 0.0, 1.0);
}
