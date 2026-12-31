// A point on a horizontal pool projects to the same UV in both views.
// Keep every block in which water could beat the main opaque depth.
struct Region {
    plane: vec4<f32>,
    scene: vec2<u32>,
    mirror: vec2<u32>,
};
@group(0) @binding(0) var<uniform> region: Region;
@group(0) @binding(1) var<storage, read_write> marks: array<atomic<u32>>;
@group(0) @binding(2) var opaque: texture_depth_2d;
@group(0) @binding(3) var<storage, read> coverage: array<u32>;

const EDGE = 8u;
var<workgroup> open: atomic<u32>;

fn blocks() -> vec2<u32> {
    return (region.scene + EDGE - 1u) / EDGE;
}

fn pitch() -> u32 {
    return (blocks().x + 31u) / 32u;
}

@compute @workgroup_size(EDGE, EDGE)
fn collect(@builtin(global_invocation_id) id: vec3<u32>,
           @builtin(local_invocation_index) lane: u32,
           @builtin(workgroup_id) group: vec3<u32>) {
    if all(id.xy < region.scene) {
        let z = textureLoad(opaque, vec2<i32>(id.xy), 0);
        let uv = (vec2<f32>(id.xy) + 0.5) / vec2<f32>(region.scene);
        let xy = uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
        // A clear pixel, a hit below the surface or an uncertain depth
        // must stay open. The eye is on the positive side of the plane.
        if z >= 1.0 || !(dot(region.plane, vec4<f32>(xy, z, 1.0)) > 0.000002) {
            atomicStore(&open, 1u);
        }
    }
    workgroupBarrier();
    if lane != 0u || atomicLoad(&open) == 0u { return; }

    // Match the UV clamp in world_reflection_capture, plus two mirror
    // texels for filtering and projection rounding. Round out in blocks.
    let margin = 0.012 + 2.0 / vec2<f32>(region.mirror);
    let pad = vec2<u32>(ceil(margin * vec2<f32>(region.scene) / f32(EDGE)));
    let lower = max(group.xy, pad) - pad;
    let upper = min(group.xy + pad, blocks() - 1u);
    for (var word = lower.x / 32u; word <= upper.x / 32u; word++) {
        let x = word * 32u;
        let lo = max(lower.x, x) - x;
        let hi = min(upper.x, x + 31u) - x;
        let bits = (0xffffffffu << lo) & (0xffffffffu >> (31u - hi));
        for (var y = lower.y; y <= upper.y; y++) {
            atomicOr(&marks[y * pitch() + word], bits);
        }
    }
}

@vertex
fn triangle(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = vec2<f32>(f32(i & 1u), f32(i >> 1u)) * 4.0 - 1.0;
    return vec4<f32>(xy, 1.0, 1.0);
}

@fragment
fn fill(@builtin(position) pixel: vec4<f32>) -> @builtin(frag_depth) f32 {
    let uv = pixel.xy / vec2<f32>(region.mirror);
    let block = vec2<u32>(uv * vec2<f32>(region.scene) / f32(EDGE));
    let word = coverage[block.y * pitch() + block.x / 32u];
    return f32((word >> (block.x % 32u)) & 1u);
}
