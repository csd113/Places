// Three colour moments let opposing lamps tint different sides of a model.
// A valid black result is reusable, unlike a missing light grid.
struct DominantLight {
    // Weighted reciprocal source distance. Zero is uninitialized and
    // a negative value records a valid sample with no visible local key.
    red: vec3<f32>, inverse_distance: f32,
    green: vec3<f32>, peak: f32,
    blue: vec3<f32>, weight: f32,
    // Same cubic weights for direction and angular emitter radius.
    incident: vec4<f32>,
};

// World vertices need only the first ten rows. The screen batch reads
// the reduced shadow direction and colour after probe publication.
struct EntityLight {
    span: vec4<f32>,
    bands: array<vec4<f32>,9>,
    dominant: array<DominantLight,3>,
    direction: vec4<f32>,
    blocked: vec4<f32>,
};

struct ShadowFace {
    plane: vec4<f32>,
    rect: vec4<f32>,
};

struct EntityReceiver {
    centre: vec3<f32>,
    index: u32,
    span: vec4<f32>,
    reach: f32, count: u32, height: f32, detailed: u32,
    faces: array<ShadowFace,4>,
};
