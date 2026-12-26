
struct Shaded {
    // Linear HDR radiance before exposure and display encoding.
    color: vec3<f32>,
    alpha: f32,
    receiver: vec2<u32>,
    ambient_fraction: f32,
};
