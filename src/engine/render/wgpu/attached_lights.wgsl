// Projection and coverage for the player's higher-resolution spot depth.
struct BeamUniform {
    view_projection: mat4x4<f32>,
    position_range: vec4<f32>,
};
@group(4) @binding(0) var<uniform> local_beam: BeamUniform;
@group(4) @binding(1)
var flashlight_depth: texture_depth_2d;
@group(4) @binding(2)
var flashlight_sampler: sampler_comparison;

@group(4) @binding(3) var<storage,read> world_geometry: array<vec4<u32>>;
@group(4) @binding(4) var<storage,read> rigid_geometry: array<vec4<u32>>;
@group(4) @binding(5) var<storage,read> actors: array<VisibilityNode>;
@group(4) @binding(6) var<storage,read> posed_faces: array<VisibilityTriangle>;
@group(4) @binding(8) var<storage,read> bodies: array<RayBranch>;
@group(4) @binding(9) var<storage,read> posed_materials: array<vec4<u32>>;
