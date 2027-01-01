// Three colour moments let opposing lamps tint different sides of a model.
// A valid black result is reusable, unlike a missing light grid.
struct DominantLight {
    red: vec3<f32>, valid: u32,
    green: vec3<f32>, peak: f32,
    blue: vec3<f32>, weight: f32,
};

// Only the first ten rows travel through the vertex path. The last nine
// stay local to the gather and survive ordinary diffuse publications.
struct EntityLight {
    span: vec4<f32>,
    bands: array<vec4<f32>,9>,
    dominant: array<DominantLight,3>,
};
