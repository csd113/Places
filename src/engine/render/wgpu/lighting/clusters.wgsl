@group(0) @binding(0) var<uniform> projection: mat4x4<f32>;
@group(0) @binding(1) var<storage, read> lights: Lights;
@group(0) @binding(2) var<storage, read_write> membership: array<u32>;

// Ceiling attenuation is bounded by a horizontal disc swept down a
// finite interval. Project its radius into each plane's horizontal
// component, retaining the existing numerical padding on all axes.
fn plane_extent(plane: vec3<f32>, radius: f32, drop: f32) -> f32 {
    if drop > 0.0 {
        return radius * length(plane.xz) + 0.001 * abs(plane.y);
    }
    return radius * length(plane);
}

fn inside_plane(plane: vec4<f32>, center: vec4<f32>, radius: f32, drop: f32) -> bool {
    return dot(plane, center) + max(0.0, -drop * plane.y) >= -plane_extent(plane.xyz,radius,drop);
}

@compute @workgroup_size(64)
fn assign(@builtin(global_invocation_id) thread: vec3<u32>) {
    let grid = lights.grid;
    let cell = thread.x;
    let word = thread.y;
    let xy = grid.x * grid.y;
    if cell >= xy * grid.z || word >= grid.w { return; }
    let tile = vec2<u32>(cell % grid.x, (cell / grid.x) % grid.y);
    let slice = cell / xy;
    let scale = 2.0 / vec2<f32>(grid.xy);
    let lo = vec2<f32>(tile) * scale - vec2<f32>(1.0);
    let hi = lo + scale;
    let rows = transpose(projection);
    let left = rows[0] - lo.x * rows[3];
    let right = hi.x * rows[3] - rows[0];
    let bottom = rows[1] - lo.y * rows[3];
    let top = hi.y * rows[3] - rows[1];
    let zmin = CLUSTER_NEAR * exp2(CLUSTER_LOG_RANGE * f32(slice) / f32(grid.z));
    let zmax = CLUSTER_NEAR * exp2(CLUSTER_LOG_RANGE * f32(slice + 1u) / f32(grid.z));
    var bits = 0u;
    for (var lane = 0u; lane < 32u; lane++) {
        let index = word * 32u + lane;
        if index >= lights.counts.x { break; }
        let light = lights.items[index];
        let ultraviolet = (light.flags.z & 255u) < 2u && light.axis_u.w > 0.0;
        if light.flags.w == 0u && light.focus.w == 0.0 && !ultraviolet { continue; }
        let center = vec4<f32>(light.position_range.xyz, 1.0);
        let radius = light.position_range.w + light.radiance_extent.w + 0.001;
        let drop = select(0.0,light.axis_v.w,(light.flags.z & 255u)==1u);
        let depth = dot(rows[3], center);
        let extent = plane_extent(rows[3].xyz,radius,drop);
        let down = -drop * rows[3].y;
        if slice > 0u && depth + max(0.0, down) + extent < zmin { continue; }
        if slice + 1u < grid.z && depth + min(0.0, down) - extent > zmax { continue; }
        if inside_plane(left, center, radius, drop) && inside_plane(right, center, radius, drop)
            && inside_plane(top, center, radius, drop) && inside_plane(bottom, center, radius, drop) {
            bits |= (1u << lane);
        }
    }
    membership[cell * grid.w + word] = bits;
}
