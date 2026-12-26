// The colour of a fixture face is live. Its fitted sheet and any vertex
// modulation remain independent of the power multiplier.
fn surface_emission(in: VsOut, base_linear: vec3<f32>) -> vec3<f32> {
    var mask = vec3<f32>(1.0);
    if (material.emission_mask_enabled > 0.5) {
        mask = textureSample(emission_texture, emission_sampler, in.uv).rgb;
    }
    let color = material.emission_color * mix(vec3<f32>(1.0), in.color.rgb, material.emission_vertex);
    return color * mask * base_linear * material.emission_scale;
}
