
// The reference's lit term, in linear light:
// `tex_color.rgb * v_color.rgb * light * (1.0 - u_emission_vertex)`.
fn lit_linear(base_linear: vec3<f32>, vertex_color: vec3<f32>, light: vec3<f32>, emission_vertex: f32) -> vec3<f32> {
    return base_linear * vertex_color * light * (1.0 - emission_vertex);
}

// Camera-relative neutral light for checking shape and pigment while editing.
fn inspection_light(normal: vec3<f32>, view: vec3<f32>) -> f32 {
    let side = dot(normal, vec3<f32>(0.48, 0.77, 0.42));
    return 0.42 + 0.42 * max(side, 0.0) + 0.25 * max(dot(normal,view), 0.0);
}
