struct SurfaceTexel {
    irradiance: vec4<f32>,
    direction: vec4<f32>,
}

struct Rectangle {
    chart: vec4<u32>, // interior origin and size
    gutter: vec4<u32>, // clipped outer origin and width/height
    source: vec4<u32>, // first texel, page slot
}

@group(0) @binding(0) var<storage, read> solved: array<SurfaceTexel>;
@group(0) @binding(1) var<storage, read> rectangles: array<Rectangle>;
@group(0) @binding(2) var<storage, read> jobs: array<vec2<u32>>;
@group(0) @binding(3) var<storage, read_write> atlas: array<vec2<u32>>;
@group(0) @binding(4) var<uniform> params: vec4<u32>; // edge, page pixels

const ROW_GROUPS: u32 = 1024u;
const LANES: u32 = 64u;

@compute @workgroup_size(64)
fn clear(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let index = (group.y * ROW_GROUPS + group.x) * LANES + lane;
    if index < arrayLength(&atlas) {
        atlas[index] = vec2(0u, 0x38000000u); // RGB zero, reserved alpha 0.5
    }
}

@compute @workgroup_size(64)
fn assemble(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let index = group.y * ROW_GROUPS + group.x;
    if index >= arrayLength(&jobs) {
        return;
    }
    let job = jobs[index];
    let rect = rectangles[job.x];
    let pixel = job.y + lane;
    if pixel >= rect.gutter.z * rect.gutter.w {
        return;
    }
    let pixel_position = rect.gutter.xy + vec2(pixel % rect.gutter.z, pixel / rect.gutter.z);
    let nearest = clamp(pixel_position, rect.chart.xy, rect.chart.xy + rect.chart.zw - 1u) - rect.chart.xy;
    let texel = solved[rect.source.x + nearest.y * rect.chart.z + nearest.x];
    let page = 2u * params.y * rect.source.y;
    let offset = page + pixel_position.y * params.x + pixel_position.x;
    atlas[offset] =
        vec2(pack2x16float(texel.irradiance.rg), pack2x16float(texel.irradiance.ba));
    atlas[offset + params.y] =
        vec2(pack2x16float(texel.direction.rg), pack2x16float(texel.direction.ba));
}
