override display_target: bool = false;
const POSED_DIRECT_ENABLED:bool = true;
const POSED_RESIDUAL_ENABLED:bool = true;
const POSED_FALLBACK_ENABLED:bool = true;

// Shared material shader for static, movable and character meshes.
// Base colour sampling returns linear RGB. Vertex colours modulate material
// response. Direct and indirect light, sheen, reflection and emission accumulate
// in linear HDR before exposure. Alpha is straight coverage. Normal and mask
// samples stay in the numeric texture domain.
// Alpha is straight coverage. Numeric normal/mask samples remain linear data.
// Authored fog/storm display colours decode once before linear mixing.
// Missing model normals use the geometric triangle normal; authored normals
// use the inverse transpose and tangents use the linear model transform.
//
// Coordinate convention: `camera.view_projection` is the Places camera matrix
// with the single OpenGL -> wgpu clip-space correction already applied on the
// CPU (`render::wgpu::world::clip_correction`), so this shader does no sign
// flips, no Y negation and no depth remapping. The column-major `mat4x4<f32>`
// memory layout is exactly what `CameraUniform` writes, and the material and
// environment uniform fields and offsets are exactly what `MaterialUniform`
// and `EnvironmentUniform` write.

struct Camera {
    // Clip-space view-projection; wgpu depth range (z in [0, 1]).
    view_projection: mat4x4<f32>,
    // World-space eye position, the reference's `u_camera_pos`. Offset 64.
    position: vec3<f32>,
    // Neutral inspection (-1), scene (0), or development diagnostic (>0).
    view_mode: f32,
    // World-space capture half-space; zero for ordinary/probe/UI views.
    clip_plane: vec4<f32>,
};

struct Material {
    // Sheen colour; the reference's `u_specular`.
    specular: vec3<f32>,
    // Shader-facing roughness (`1 - shine`), the reference's `u_roughness`.
    roughness: f32,
    // Normal-map `xy` scale.
    normal_strength: f32,
    // Cut-out threshold of the `fs_cutout` entry point.
    alpha_cutoff: f32,
    // Alpha multiplier.
    opacity: f32,
    // Bit 0: normal map bound and enabled. Bit 1: surface response enabled.
    // Bit 2: reflection eligible.
    flags: u32,
    // `specular Ã— authored strength`, the reference's `u_reflect_strength`.
    reflection_strength: vec3<f32>,
    // 0 none, 1 probe, 2 planar; the reference's `u_reflect_mode`.
    reflection_mode: u32,
    // `emissive Ã— intensity`, the reference's `u_emission_color`.
    emission_color: vec3<f32>,
    // Whether the emission mask texture is bound (the reference's
    // `u_emission_mask_enabled`).
    emission_mask_enabled: f32,
    // 1 when the vertex colour itself is the emission (fixture faces).
    emission_vertex: f32,
    // Animated emission multiplier, 1.0 without an animation.
    emission_scale: f32,
    // Independent UV response, linear pigment and albedo tints; 112 bytes, align 16.
    uv_response: f32,
    uv_mask_enabled: f32,
    uv_tint: vec3<f32>,
    glass_frosting: f32,
    albedo_tint: vec4<f32>,
};

// Shared atmosphere and per-draw transforms. See EnvironmentUniform.
struct Environment {
    // The reference's `u_model`: the object transform; identity for the static
    // world and for props, the moving transform for a dynamic object.
    model: mat4x4<f32>,
    normal_model: array<vec4<f32>, 3>,
    posed_root: f32,
    posed_ambient_base: f32,
    // Per-instance opacity multiplier. `1.0` for the static world
    // and for every draw without a fade; a character instance installs its
    // clamped fade opacity, which multiplies fragment alpha. Scene and bloom
    // blending apply that straight coverage once.
    opacity: f32,
    local_probes: u32,
    // The reference's `u_fog_color`.
    fog_color: vec3<f32>,
    // The reference's `u_fog_density`.
    fog_density: f32,
    // The reference's `u_fog_reference_y`.
    fog_reference_y: f32,
    // The reference's `u_fog_height_gain`.
    fog_height_gain: f32,
    fog_region_count: u32,
    entity_slot: u32,
    // The reference's `u_planar_matrix`: the mirrored view-projection.
    planar_matrix: mat4x4<f32>,
    // The reference's `u_planar_plane`: `xyz` the unit normal, `w` the offset.
    planar_plane: vec4<f32>,
    // The level's regional fog volumes, the live ones first in authoring
    // order. Unused slots are all zero, so a read past the count adds nothing.
    fog_regions: array<FogRegion, 16u>,
    storm: Storm,
};

const MATERIAL_FLAG_NORMAL_ENABLED: u32 = 1u;
const MATERIAL_FLAG_RIBBED_GLASS: u32 = 16u;
const MATERIAL_FLAG_LOCAL_PROBES: u32 = 32u;
const MATERIAL_FLAG_RESPONSE_ENABLED: u32 = 2u;

@group(4) @binding(7) var<storage,read> posed_ambient_values:array<vec4<f32>>;
// When body self-shadowing is off, traced visibility may omit only the
// receiving actor. Its geometry still blocks every other receiver.
fn excluded_root() -> u32 {
    return select(0u, u32(max(0.0, environment.posed_root)), environment.posed_ambient_base <= 0.0);
}


// Group 0 is the frame camera.
@group(0) @binding(0)
var<uniform> camera: Camera;

// Group 1 is the texture cache's one base texture + sampler pair, supplied per
// draw at bind time. The sampler is the repeating linear or repeating nearest
// policy (the player's filtering setting); the wrap mode tiles UVs beyond one
// repeat.
@group(1) @binding(0)
var base_texture: texture_2d<f32>;
@group(1) @binding(1)
var base_sampler: sampler;

// Group 2 is the resolved material: parameters, the normal map (or the shared
// white fallback with the fetch gated off) and its sampler, and the emission
// mask (or the same fallback with its fetch gated off).
@group(2) @binding(0)
var<uniform> material: Material;
@group(2) @binding(1)
var normal_texture: texture_2d<f32>;
@group(2) @binding(2)
var normal_sampler: sampler;
@group(2) @binding(3)
var emission_texture: texture_2d<f32>;
@group(2) @binding(4)
var emission_sampler: sampler;
@group(2) @binding(5)
var uv_texture: texture_2d<f32>;
@group(2) @binding(6)
var uv_sampler: sampler;

// Both live anchors participate according to receiver position.
@group(3) @binding(0)
var<uniform> environment: Environment;
@group(3) @binding(1)
var probe_other: texture_cube<f32>;
@group(3) @binding(4)
var probe_map: texture_cube<f32>;
@group(3) @binding(5)
var planar_map: texture_2d<f32>;
@group(3) @binding(6)
var reflection_sampler: sampler;

struct WorldVertex {
    // World-space position, pre-transformed by the CPU builder.
    @location(0) position: vec3<f32>,
    // Unit geometric normal.
    @location(1) normal: vec3<f32>,
    // World tiling UV, already scaled by the material's tiling period.
    @location(2) uv: vec2<f32>,
    // Linear vertex colour and straight alpha.
    @location(3) color: vec4<f32>,
    // Unit UV-u tangent.
    @location(4) tangent: vec3<f32>,
    // Bitangent sign: cross(normal, tangent) * handedness is UV-v.
    @location(5) handedness: f32,
    @location(10) water_surface: f32,
};

struct EntityLight {
    span: vec4<f32>,
    bands: array<vec4<f32>,9>,
};
@group(4) @binding(16) var<storage,read> entity_lighting: array<EntityLight>;

struct VsOut {
    // The colour pass tests against the receiver pass's projected depth.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) world_normal: vec3<f32>,
    @location(3) world_tangent: vec3<f32>,
    @location(4) handedness: f32,
    // World-space fragment position, the reference's `v_world_pos`.
    @location(5) world_position: vec3<f32>,
    @location(6) entity_r: vec4<f32>,
    @location(7) entity_g: vec4<f32>,
    @location(9) entity_b: vec4<f32>,
    @location(8) local_position: vec3<f32>,
    @location(11) water_surface: f32,
    @location(12) @interpolate(flat) water_node_hint: u32,
    @location(15) self_ambient: vec4<f32>,
};

fn world_vertex(vertex: WorldVertex, vertex_index: u32) -> VsOut {
    return placed_vertex(vertex,vertex_index,environment.entity_slot);
}

fn placed_vertex(vertex: WorldVertex, vertex_index: u32, slot: u32) -> VsOut {
    let world = environment.model * vec4<f32>(vertex.position, 1.0);
    var out: VsOut;
    out.clip = camera.view_projection * world;
    out.self_ambient = vec4<f32>(0.0);
    if (environment.posed_ambient_base > 0.0) {
        let ambient_index = u32(environment.posed_ambient_base - 1.0) + vertex_index;
        if (ambient_index < arrayLength(&posed_ambient_values)) { out.self_ambient = posed_ambient_values[ambient_index]; }
    }
    out.uv = vertex.uv;
    out.color = vertex.color;
    out.water_surface = min(vertex.water_surface, 1.0);
    out.water_node_hint = u32(max(vertex.water_surface - 1.0, 0.0));
    // Normals use the inverse transpose; tangents use the model transform.
    // The material stage normalizes and re-orthogonalizes the frame.
    let normal_matrix = mat3x3<f32>(environment.normal_model[0].xyz, environment.normal_model[1].xyz, environment.normal_model[2].xyz);
    out.world_normal = normal_matrix * vertex.normal;
    out.world_tangent = (environment.model * vec4<f32>(vertex.tangent, 0.0)).xyz;
    let determinant = dot(cross(environment.model[0].xyz, environment.model[1].xyz), environment.model[2].xyz);
    out.handedness = vertex.handedness * select(1.0, -1.0, determinant < 0.0);
    // Keep the directional basis through rasterization so authored normal
    // maps and the front/back choice still affect the final diffuse colour.
    if slot!=0u {
        let index = slot-1u;
        let heights = entity_lighting[index].span.xy;
        let t = 2.0*saturate((world.y-heights.x)/max(heights.y-heights.x,0.001));
        let offset = min(u32(t),1u)*3u;
        let f = t-min(floor(t),1.0);
        out.entity_r = mix(entity_lighting[index].bands[offset],entity_lighting[index].bands[offset+3u],f);
        out.entity_g = mix(entity_lighting[index].bands[offset+1u],entity_lighting[index].bands[offset+4u],f);
        out.entity_b = mix(entity_lighting[index].bands[offset+2u],entity_lighting[index].bands[offset+5u],f);
    }
    out.world_position = world.xyz;
    out.local_position = vertex.position;
    return out;
}

@vertex
fn vs_main(vertex: WorldVertex, @builtin(vertex_index) vertex_index: u32) -> VsOut { return world_vertex(vertex, vertex_index); }

// Decode authored fog/storm display colours before linear mixing.
fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}
