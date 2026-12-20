enable wgpu_ray_query;

const MISS: u32 = 0xffffffffu;
const EPS: f32 = 0.00000011920928955078125;
const AIR_OFFSET: f32 = 4.0 * EPS;
const FAR: f32 = 1.0e30;

struct Receiver {
    position_surface: vec4<f32>,
    origin: vec4<f32>,
    normal: vec4<f32>,
    attenuation: vec4<f32>,
    rotation_01: vec4<f32>,
    rotation_2: vec4<f32>,
}

struct Light {
    irradiance: vec4<f32>,
    red: vec4<f32>,
    green: vec4<f32>,
    blue: vec4<f32>,
    surface: vec4<f32>,
}

struct Parameters {
    dispatch: vec4<u32>, // first receiver, count, samples, order or direct fine-source table
    surfaces: vec4<u32>, // triangles, charts, surface ranges, chart indices
    sources: vec4<u32>,  // local lights, local count, global lights, global count
    grid: vec4<u32>,     // cell ranges, representatives, recovery target, directions
    dimensions: vec4<u32>,
    volume: vec4<u32>,   // water records, water count, sky enabled, ray flags
    min_cell: vec4<f32>,
    sky: vec4<f32>,
    selected: vec4<u32>,
    recovery: vec4<u32>, // always-on sources, count, scene without emitters
    materials: vec4<u32>, // opaque mapping, alpha records, alpha triangles, has blend
    window: vec4<u32>, // probe-local start, paired bounce field stride (zero for single)
}

struct Hit {
    surface: u32,
    distance: f32,
    uv: vec2<f32>,
}

@group(0) @binding(0) var geometry: acceleration_structure;
@group(0) @binding(1) var<storage, read> receivers: array<Receiver>;
@group(0) @binding(2) var<storage, read> scene: array<vec4<f32>>;
// Scene-wide triangle attributes and exact numeric alpha, indexed with the TLAS.
@group(0) @binding(18) var<storage, read> surfaces: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> previous: array<Light>;
@group(0) @binding(4) var<storage, read_write> output: array<Light>;
@group(0) @binding(5) var<uniform> params: Parameters;
@group(0) @binding(6) var<storage, read_write> counters: array<atomic<u32>>;
@group(0) @binding(7) var<storage, read_write> total: array<Light>;

struct FilterTap {
    indices: vec4<u32>,
    weights: vec4<f32>,
    position: vec4<f32>,
}

struct SurfaceTexel {
    irradiance: vec4<f32>,
    direction: vec4<f32>,
}

@group(0) @binding(8) var<storage, read> filter_taps: array<FilterTap>;
@group(0) @binding(9) var<storage, read_write> filtered: array<SurfaceTexel>;
@group(0) @binding(10) var<storage, read> direct_tile: array<Light>;
@group(0) @binding(11) var<storage, read_write> probe_activation: array<vec4<f32>>;
@group(0) @binding(12) var<storage, read> phase_candidates: array<vec4<f32>>;
@group(0) @binding(13) var<storage, read_write> phase_rooms: array<u32>;

// Per-lane counts incur only one atomic update per receiver and category.
var<private> counts: vec4<u32>;
var<private> visibility: u32;
var<private> fine_rect_rays: u32;
var<workgroup> gathered: array<Light, 32>;
var<workgroup> gathered_counts: array<vec4<u32>, 32>;

fn empty_light() -> Light {
    let zero = vec4(0.0);
    return Light(zero, zero, zero, zero, zero);
}

fn add_light(a: Light, b: Light) -> Light {
    return Light(a.irradiance + b.irradiance, a.red + b.red, a.green + b.green,
        a.blue + b.blue, a.surface + b.surface);
}

@compute @workgroup_size(64)
fn separate_indirect(@builtin(global_invocation_id) id: vec3<u32>,
    @builtin(local_invocation_index) lane: u32) {
    let count = arrayLength(&previous);
    if id.x >= count {
        return;
    }
    let combined = previous[id.x];
    let direct = direct_tile[id.x];
    // Keep signed moments and the exact residual. The consumers own any clamping.
    output[id.x] = Light(combined.irradiance - direct.irradiance, combined.red - direct.red,
        combined.green - direct.green, combined.blue - direct.blue, combined.surface - direct.surface);
    if lane == 0u {
        atomicAdd(&counters[0], min(64u, count - id.x));
    }
}

fn add_lobe(light: Light, weight: vec3<f32>, direction: vec3<f32>, normal: vec3<f32>) -> Light {
    let half_weight = 0.5 * weight;
    let cosine = max(0.0, dot(direction, normal));
    return Light(light.irradiance + vec4(half_weight, 0.0),
        light.red + vec4(half_weight.r * direction, 0.0),
        light.green + vec4(half_weight.g * direction, 0.0),
        light.blue + vec4(half_weight.b * direction, 0.0),
        light.surface + vec4(weight * cosine, 0.0));
}

fn magnitude(point: vec3<f32>) -> f32 {
    let p = abs(point);
    return max(1.0, max(p.x, max(p.y, p.z)));
}

fn air_side(point: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    return fma(normal, vec3(AIR_OFFSET * magnitude(point)), point);
}

fn material_base(hit: RayIntersection) -> u32 {
    return params.materials.y + hit.primitive_index * 4u;
}

fn texture_coordinate(value: f32, size: i32, repeat: bool) -> i32 {
    if repeat {
        return ((i32(value) % size) + size) % size;
    }
    return clamp(i32(value), 0, size - 1);
}

fn alpha_pixel(image: vec3<u32>, point: vec2<f32>, repeat: bool) -> f32 {
    let x = u32(texture_coordinate(point.x, i32(image.y), repeat));
    let y = u32(texture_coordinate(point.y, i32(image.z), repeat));
    let pixel = y * image.y + x;
    let words = bitcast<vec4<u32>>(surfaces[image.x + pixel / 16u]);
    return f32((words[(pixel / 4u) % 4u] >> ((pixel % 4u) * 8u)) & 255u) / 255.0;
}

fn sampled_alpha(image: vec3<u32>, coordinates: vec2<f32>, repeat: bool) -> f32 {
    if image.y == 0u {
        return 1.0;
    }
    let uv = select(clamp(coordinates, vec2(0.0), vec2(1.0)), fract(coordinates), repeat);
    let at = uv * vec2<f32>(image.yz) - vec2(0.5);
    let pixel = floor(at);
    let fraction = at - pixel;
    let top = mix(alpha_pixel(image, pixel, repeat),
        alpha_pixel(image, pixel + vec2(1.0, 0.0), repeat), fraction.x);
    let bottom = mix(alpha_pixel(image, pixel + vec2(0.0, 1.0), repeat),
        alpha_pixel(image, pixel + vec2(1.0, 1.0), repeat), fraction.x);
    return mix(top, bottom, fraction.y);
}

fn alpha_with_weights(weights: vec3<f32>, base: u32) -> f32 {
    let header = bitcast<vec4<u32>>(surfaces[base]);
    let first = surfaces[base + 1u];
    let last = surfaces[base + 2u];
    let vertex = surfaces[base + 3u];
    let uv = first.xy * weights.x + first.zw * weights.y + last.xy * weights.z;
    let opacity = sampled_alpha(header.yzw, uv, (bitcast<u32>(vertex.w) & 1u) != 0u);
    return clamp(opacity * dot(vertex.xyz, weights) * last.z, 0.0, 1.0);
}

fn alpha_coverage(hit: RayIntersection, base: u32) -> f32 {
    return alpha_with_weights(vec3(1.0 - hit.barycentrics.x - hit.barycentrics.y,
        hit.barycentrics), base);
}

fn is_blend(base: u32) -> bool {
    return (bitcast<u32>(surfaces[base + 3u].w) & 2u) != 0u;
}

fn solid_hit(origin: vec3<f32>, direction: vec3<f32>, flags: u32,
    minimum: f32, maximum: f32) -> RayIntersection {
    var query_state: ray_query;
    rayQueryInitialize(&query_state, geometry, RayDesc(flags, 0xffu, minimum, maximum, origin, direction));
    if params.materials.z == 0u {
        let progressed = rayQueryProceed(&query_state);
    } else {
        // Opaque triangles commit in hardware. Cutouts get a candidate
        // callback; rejected texels leave the traversal open behind them.
        while rayQueryProceed(&query_state) {
            let hit = rayQueryGetCandidateIntersection(&query_state);
            if hit.kind != RAY_QUERY_INTERSECTION_TRIANGLE || hit.t <= 0.0 {
                continue;
            }
            let base = material_base(hit);
            if !is_blend(base) && alpha_coverage(hit, base) >= surfaces[base + 2u].w {
                rayQueryConfirmIntersection(&query_state);
            }
        }
    }
    return rayQueryGetCommittedIntersection(&query_state);
}

fn blend_throughput(origin: vec3<f32>, direction: vec3<f32>, limit: f32) -> f32 {
    if params.materials.w == 0u || limit <= 0.0 {
        return 1.0;
    }
    var total = 1.0;
    var minimum = 0.0;
    // Select one physical crossing at a time. Multiple triangles with the
    // same ray distance use the strongest coverage once, including shared edges.
    // Keep the query outside the loop so Metal can reinitialize it in place.
    var query_state: ray_query;
    while minimum < limit {
        counts.w += 1u;
        rayQueryInitialize(&query_state, geometry, RayDesc(RAY_FLAG_CULL_OPAQUE, 0xffu,
            minimum, limit, origin, direction));
        var nearest = limit;
        var coverage = 0.0;
        while rayQueryProceed(&query_state) {
            let hit = rayQueryGetCandidateIntersection(&query_state);
            if hit.kind != RAY_QUERY_INTERSECTION_TRIANGLE || hit.t <= 0.0
                || hit.t < minimum || hit.t > nearest {
                continue;
            }
            let base = material_base(hit);
            if is_blend(base) && hit.t < limit {
                let opacity = alpha_coverage(hit, base);
                if opacity <= 0.0 {
                    continue;
                }
                if hit.t < nearest {
                    nearest = hit.t;
                    coverage = opacity;
                } else {
                    coverage = max(coverage, opacity);
                }
            }
        }
        if nearest == limit {
            break;
        }
        total *= 1.0 - coverage;
        if total == 0.0 {
            break;
        }
        minimum = bitcast<f32>(bitcast<u32>(nearest) + 1u);
    }
    return total;
}

fn closest(origin: vec3<f32>, direction: vec3<f32>) -> Hit {
    let hit = solid_hit(origin, direction, 0u, 0.0, FAR);
    if hit.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit.t > 0.0 {
        var surface = 0u;
        if hit.geometry_index == 0u {
            surface = bitcast<u32>(surfaces[params.materials.x + hit.primitive_index].x);
        } else {
            surface = bitcast<u32>(surfaces[material_base(hit)].x);
        }
        return Hit(surface, hit.t, hit.barycentrics);
    }
    return Hit(MISS, FAR, vec2(0.0));
}

fn occluded(origin: vec3<f32>, direction: vec3<f32>, limit: f32) -> bool {
    let hit = solid_hit(origin, direction, RAY_FLAG_TERMINATE_ON_FIRST_HIT, 0.0, limit);
    return hit.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit.t > 0.0 && hit.t < limit;
}

fn visible(origin: vec3<f32>, endpoint: vec3<f32>) -> bool {
    return segment_visibility(origin, endpoint, false, false) > 0.0;
}

fn visible_post(origin: vec3<f32>, endpoint: vec3<f32>) -> bool {
    return segment_visibility(origin, endpoint, true, false) > 0.0;
}

fn segment_visibility(origin: vec3<f32>, endpoint: vec3<f32>, check_contact: bool,
    blend: bool) -> f32 {
    let delta = endpoint - origin;
    let distance = length(delta);
    let limit = distance - AIR_OFFSET * max(distance, magnitude(endpoint));
    if limit <= 0.0 {
        return 1.0;
    }
    let direction = delta / distance;
    counts.w += 1u;
    if occluded(origin, direction, limit) {
        return 0.0;
    }
    if check_contact {
        counts.w += 1u;
        if origin_contact(origin, direction, limit) {
            return 0.0;
        }
    }
    if blend {
        return blend_throughput(origin, direction, limit);
    }
    return 1.0;
}

fn origin_contact(origin: vec3<f32>, direction: vec3<f32>, limit: f32) -> bool {
    // On a hard join the original ray can start exactly on an adjacent face.
    // Move back and test only the floating-point contact interval in front.
    let point_scale = magnitude(origin);
    let tolerance = EPS * point_scale;
    let launch = fma(-direction, vec3(AIR_OFFSET * point_scale), origin);
    let distance_to_origin = dot(origin - launch, direction);
    let hit = solid_hit(launch, direction,
        RAY_FLAG_TERMINATE_ON_FIRST_HIT | RAY_FLAG_CULL_BACK_FACING,
        max(0.0, distance_to_origin - tolerance),
        distance_to_origin + min(tolerance, limit));
    return hit.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit.front_face;
}

fn water_at(point: vec3<f32>) -> vec3<f32> {
    if any((bitcast<vec3<u32>>(point) & vec3(0x7f800000u)) == vec3(0x7f800000u)) {
        return vec3(1.0);
    }
    var transmission = vec3(1.0);
    for (var i = 0u; i < params.volume.y; i++) {
        let body = params.volume.x + 3u * i;
        let box = scene[body];
        let depth = scene[body + 1u];
        let footprint = point.xz;
        if point.y > depth.x {
            continue;
        }
        if depth.z > 0.0 {
            let delta = footprint - (box.xz + box.yw) * 0.5;
            if fma(delta.x, delta.x, delta.y * delta.y) >= depth.z * depth.z {
                continue;
            }
        } else if any(footprint < box.xz) || any(footprint > box.yw) {
            continue;
        }
        let reach = clamp(depth.x - point.y, 0.0, max(depth.x - depth.y, 0.0));
        if reach > 0.0 {
            transmission *= exp(-max(scene[body + 2u].xyz, vec3(0.0)) * reach);
        }
    }
    return transmission;
}

fn mark_visibility(throughput: f32, tap: u32) {
    visibility = (visibility ^ (tap * 2u + u32(throughput > 0.0))) * 16777619u;
    if throughput > 0.0 && throughput < 1.0 {
        visibility = (visibility ^ bitcast<u32>(throughput)) * 16777619u;
    }
}

fn add_rect_tap(value: Light, offset: vec3<f32>, normal: vec3<f32>,
    weight: vec3<f32>, directional: bool) -> Light {
    let distance = length(offset);
    if distance <= 0.000001 {
        return value;
    }
    let direction = offset / distance;
    let emission = select(1.0, max(direction.y, 0.0), directional);
    return add_lobe(value, weight * emission, direction, normal);
}

fn adaptive_rect(value: Light, point: vec3<f32>, origin: vec3<f32>, normal: vec3<f32>,
    weight: vec3<f32>, directional: bool, source: u32, coarse: u32, fine: u32) -> Light {
    var transmission: array<f32, 9>;
    var mixed = false;
    for (var tap = 0u; tap < 9u; tap++) {
        let through = segment_visibility(origin, scene[coarse + tap].xyz, false, true);
        transmission[tap] = through;
        mixed = mixed || bitcast<u32>(through) != bitcast<u32>(transmission[0]);
        mark_visibility(through, 9u * source + tap);
    }
    let tap_weight = weight / select(9.0, 45.0, mixed);
    var light = value;
    for (var tap = 0u; tap < 9u; tap++) {
        let through = transmission[tap];
        if through > 0.0 {
            light = add_rect_tap(light, scene[coarse + tap].xyz - point, normal,
                tap_weight * through, directional);
        }
    }
    if mixed {
        let before = counts.w;
        for (var tap = 0u; tap < 36u; tap++) {
            let sample = scene[fine + tap].xyz;
            let through = segment_visibility(origin, sample, false, true);
            if through > 0.0 {
                light = add_rect_tap(light, sample - point, normal, tap_weight * through, directional);
            }
        }
        fine_rect_rays += counts.w - before;
    }
    return light;
}

fn direct(point: vec3<f32>, origin: vec3<f32>, normal: vec3<f32>,
    attenuation: vec3<f32>, track: bool, sources: vec4<u32>, fine_sources: u32) -> Light {
    var value = empty_light();
    for (var i = 0u; i < sources.y; i++) {
        let base = sources.x + 12u * i;
        let center = scene[base];
        let color = scene[base + 1u];
        let limits = scene[base + 2u];
        let mode = bitcast<vec4<u32>>(limits);
        let distance_to_point = point - center.xyz;
        var distance = length(distance_to_point);
        let directional = mode.w != 0u;
        if directional {
            distance = length(max(abs(distance_to_point.xz) - limits.xy, vec2(0.0)));
        }
        let t = distance / center.w;
        if t >= 1.0 {
            if track {
                mark_visibility(0.0, 9u * i + 2u);
            }
            continue;
        }
        let remaining = 1.0 - t;
        var falloff = remaining * remaining * fma(2.0, t, 1.0);
        if mode.z == 1u {
            falloff = remaining;
        } else if mode.z == 2u {
            falloff = 1.0;
        }
        if fine_sources != 0u {
            let fine = bitcast<u32>(scene[fine_sources + i].x);
            if fine != 0u {
                let weight = color.xyz * (color.w * falloff) * attenuation;
                value = adaptive_rect(value, point, origin, normal, weight, directional,
                    i, base + 3u, fine);
                continue;
            }
        }
        for (var tap = 0u; tap < 9u; tap++) {
            let sample = scene[base + 3u + tap];
            if sample.w <= 0.0 {
                break;
            }
            let delta = sample.xyz - point;
            let d = length(delta);
            if d <= 0.000001 {
                if track {
                    mark_visibility(segment_visibility(origin, sample.xyz, false, true), 9u * i + tap);
                }
                continue;
            }
            let direction = delta / d;
            let emission = select(1.0, max(direction.y, 0.0), directional);
            let contributes = emission > 0.0 && (track || all(normal == vec3(0.0)) || dot(direction, normal) > 0.0);
            if !track && !contributes {
                continue;
            }
            let throughput = segment_visibility(origin, sample.xyz, false, true);
            if track {
                mark_visibility(throughput, 9u * i + tap);
            }
            if contributes && throughput > 0.0 {
                value = add_lobe(value, color.xyz * (color.w * falloff) * emission
                    * sample.w * attenuation * throughput, direction, normal);
            }
        }
    }
    for (var i = 0u; i < sources.w; i++) {
        let at = sources.z + 2u * i;
        let direction = scene[at];
        var throughput = 1.0;
        if direction.w != 0.0 {
            counts.w += 1u;
            throughput = 0.0;
            if !occluded(origin, direction.xyz, FAR) {
                throughput = blend_throughput(origin, direction.xyz, FAR);
            }
        }
        if track {
            mark_visibility(throughput, 9u * sources.y + i);
        }
        if throughput > 0.0 {
            value = add_lobe(value, scene[at + 1u].xyz * attenuation * throughput, direction.xyz, normal);
        }
    }
    return value;
}

fn triangle_at(surface: u32) -> u32 {
    return params.surfaces.x + surface * 6u;
}

fn same_plane(left: u32, right: u32) -> bool {
    if right == MISS {
        return false;
    }
    let a = triangle_at(left);
    let b = triangle_at(right);
    let normal = surfaces[a + 1u].xyz;
    if any(abs(normal - surfaces[b + 1u].xyz) > vec3(8.0 * EPS)) {
        return false;
    }
    let p = surfaces[a].xyz;
    let q = surfaces[b].xyz;
    return abs(dot(normal, q - p)) <= 2.0 * AIR_OFFSET * max(magnitude(p), magnitude(q));
}

fn local_frame(delta: vec3<f32>, u: vec3<f32>, v: vec3<f32>) -> vec2<f32> {
    let uu = dot(u, u);
    let uv = dot(u, v);
    let vv = dot(v, v);
    let determinant = fma(uu, vv, -(uv * uv));
    if determinant <= EPS * uu * vv {
        return vec2(0.0);
    }
    let du = dot(delta, u);
    let dv = dot(delta, v);
    return vec2(fma(vv, du, -(uv * dv)), fma(uu, dv, -(uv * du))) / determinant;
}

fn chart_light(point: vec3<f32>, surface: u32, normal: vec3<f32>, endpoint: vec3<f32>,
               other: ptr<function, vec3<f32>>) -> vec4<f32> {
    let range = bitcast<vec2<u32>>(scene[params.surfaces.z + surface].xy);
    let tolerance = 8.0 * AIR_OFFSET * magnitude(point);
    for (var i = range.x; i < range.y; i++) {
        let chart = params.surfaces.y + bitcast<u32>(scene[params.surfaces.w + i].x) * 6u;
        let origin = scene[chart];
        let u_axis = scene[chart + 1u];
        let v_axis = scene[chart + 2u];
        let correction = scene[chart + 3u];
        let chart_normal = scene[chart + 4u].xyz;
        if dot(chart_normal, normal) < 1.0 - 8.0 * EPS {
            continue;
        }
        let delta = point - origin.xyz;
        let triangular = origin.w != 0.0;
        var uv = local_frame(delta, u_axis.xyz, select(v_axis.xyz + correction.xyz, v_axis.xyz, triangular));
        if !triangular && uv.x < uv.y {
            uv = local_frame(delta, u_axis.xyz + correction.xyz, v_axis.xyz);
        }
        let guard = vec2(tolerance) / max(vec2(u_axis.w, v_axis.w), vec2(tolerance));
        if any(uv < -guard) || any(uv > vec2(1.0) + guard)
            || (triangular && uv.x + uv.y > 1.0 + guard.x + guard.y)
            || abs(dot(delta, normal)) > tolerance {
            continue;
        }
        let atlas_info = bitcast<vec3<u32>>(scene[chart + 5u].xyz);
        let last = atlas_info.yz - vec2(1u);
        let xy = clamp(uv, vec2(0.0), vec2(1.0)) * vec2<f32>(last);
        let coord = vec2<u32>(floor(xy));
        let frac = fract(xy);
        var weight_sum = 0.0;
        var result = vec3(0.0);
        for (var tap = 0u; tap < 4u; tap++) {
            let axis = vec2(tap & 1u, tap >> 1u);
            let q = min(coord + axis, last);
            let weight_axis = select(vec2(1.0) - frac, frac, axis != vec2(0u));
            let w = weight_axis.x * weight_axis.y;
            if w <= 0.0 {
                continue;
            }
            let ri = atlas_info.x + q.y * atlas_info.y + q.x;
            let receiver = receivers[ri];
            if same_plane(surface, bitcast<u32>(receiver.position_surface.w)) && visible(receiver.origin.xyz, endpoint) {
                result += previous[ri].surface.xyz * w;
                if params.window.y != 0u {
                    *other += previous[params.window.y + ri].surface.xyz * w;
                }
                weight_sum += w;
            }
        }
        *other /= select(1.0, weight_sum, weight_sum > 0.0);
        return vec4(result / select(1.0, weight_sum, weight_sum > 0.0), 1.0);
    }
    return vec4(0.0);
}

fn cache_before(distance: f32, p: vec3<f32>, best: f32, q: vec3<f32>) -> bool {
    let cell = params.min_cell.w;
    if abs(distance - best) > (32.0 * EPS) * max(cell * cell, max(distance, best)) {
        return distance < best;
    }
    for (var axis = 0u; axis < 3u; axis++) {
        if abs(p[axis] - q[axis]) > (8.0 * EPS) * max(1.0, max(abs(p[axis]), abs(q[axis]))) {
            return p[axis] < q[axis];
        }
    }
    // Rust's min_by chooses the last candidate on an exact tie.
    return true;
}

fn cell_sample(cell: vec3<i32>, surface: u32, endpoint: vec3<f32>) -> u32 {
    if any(cell < vec3(0)) || any(vec3<u32>(cell) >= params.dimensions.xyz) {
        return MISS;
    }
    let xyz = vec3<u32>(cell);
    let index = xyz.x + params.dimensions.x * (xyz.y + params.dimensions.y * xyz.z);
    let range = bitcast<vec2<u32>>(scene[params.grid.x + index].xy);
    var best = MISS;
    var distance = FAR;
    var pos = vec3(0.0);
    for (var i = range.x; i < range.y; i++) {
        let entry = scene[params.grid.y + i];
        let sample = bitcast<u32>(entry.x);
        let r = receivers[sample];
        if same_plane(surface, bitcast<u32>(r.position_surface.w))
            && cache_before(entry.y, r.position_surface.xyz, distance, pos)
            && visible(r.origin.xyz, endpoint) {
            best = sample;
            distance = entry.y;
            pos = r.position_surface.xyz;
        }
    }
    return best;
}

fn cache_light(point: vec3<f32>, surface: u32, other: ptr<function, vec3<f32>>) -> vec3<f32> {
    let triangle = triangle_at(surface);
    let normal = surfaces[triangle + 1u].xyz;
    let chart = chart_light(point, surface, normal, air_side(point, normal), other);
    if chart.w != 0.0 {
        return chart.xyz;
    }
    let projected = point - normal * dot(point - surfaces[triangle].xyz, normal);
    let endpoint = air_side(projected, normal);
    let coords = (point - params.min_cell.xyz) / params.min_cell.w - vec3(0.5);
    let base = vec3<i32>(floor(coords));
    let frac = fract(coords);
    var result = vec3(0.0);
    var weight = 0.0;
    for (var tap = 0u; tap < 8u; tap++) {
        let axis = vec3(tap & 1u, (tap >> 1u) & 1u, tap >> 2u);
        let weight_axis = select(vec3(1.0) - frac, frac, axis != vec3(0u));
        let w = weight_axis.x * weight_axis.y * weight_axis.z;
        if w > 0.0 {
            let sample = cell_sample(base + vec3<i32>(axis), surface, endpoint);
            if sample != MISS {
                result += previous[sample].surface.xyz * w;
                if params.window.y != 0u {
                    *other += previous[params.window.y + sample].surface.xyz * w;
                }
                weight += w;
            }
        }
    }
    if weight > 0.0 {
        *other /= weight;
        return result / weight;
    }
    var closest_receiver = MISS;
    var best_distance = 7;
    for (var z = -2; z <= 2; z++) {
        for (var y = -2; y <= 2; y++) {
            for (var x = -2; x <= 2; x++) {
                let distance = abs(x) + abs(y) + abs(z);
                if distance < best_distance {
                    let sample = cell_sample(base + vec3(x, y, z), surface, endpoint);
                    if sample != MISS {
                        closest_receiver = sample;
                        best_distance = distance;
                    }
                }
            }
        }
    }
    if closest_receiver != MISS {
        if params.window.y != 0u {
            *other = previous[params.window.y + closest_receiver].surface.xyz;
        }
        return previous[closest_receiver].surface.xyz;
    }
    return vec3(0.0);
}

fn reflected_at(point: vec3<f32>, hit: Hit, sources: vec4<u32>) -> vec3<f32> {
    let tri = triangle_at(hit.surface);
    let normal = surfaces[tri + 1u].xyz;
    let bary = vec3(1.0 - hit.uv.x - hit.uv.y, hit.uv);
    let interpolated = surfaces[tri + 2u].xyz * bary.x + surfaces[tri + 3u].xyz * bary.y
        + surfaces[tri + 4u].xyz * bary.z;
    let shading = select(normal, normalize(interpolated), dot(interpolated, interpolated) > 1.0e-12);
    let origin = air_side(point, normal);
    return direct(origin, origin, shading, water_at(origin), false, sources, 0u).surface.xyz;
}

// Both layers see the same intersection and transmission. Only the first
// layer may receive sky. Each order reads its own complete previous field.
fn bounce_ray(r: Receiver, direction: vec3<f32>, scale: f32,
              other: ptr<function, vec3<f32>>) -> vec3<f32> {
    let surface = bitcast<u32>(r.position_surface.w);
    var geometric = r.normal.xyz;
    if surface != MISS {
        geometric = surfaces[triangle_at(surface) + 1u].xyz;
    }
    if dot(direction, geometric) <= 0.0 {
        return vec3(0.0);
    }
    counts.x += 1u;
    let hit = closest(r.origin.xyz, direction);
    let throughput = blend_throughput(r.origin.xyz, direction, hit.distance);
    if hit.surface == MISS {
        counts.z += 1u;
        return select(vec3(0.0), params.sky.xyz * scale * r.attenuation.xyz * throughput,
            params.volume.z != 0u && params.dispatch.w == 0u);
    }
    counts.y += 1u;
    let tri = triangle_at(hit.surface);
    let normal = surfaces[tri + 1u].xyz;
    if dot(direction, normal) >= 0.0 {
        return vec3(0.0);
    }
    let point = r.origin.xyz + direction * hit.distance;
    var radiance = vec3(0.0);
    if params.dispatch.w == 0u {
        radiance = reflected_at(point, hit, params.sources);
        if params.window.y != 0u {
            *other = reflected_at(point, hit, params.selected);
        }
    } else {
        radiance = cache_light(point, hit.surface, other);
    }
    if params.window.y != 0u {
        *other = surfaces[tri + 5u].xyz * (*other) * scale * r.attenuation.xyz * throughput;
    }
    return surfaces[tri + 5u].xyz * radiance * scale * r.attenuation.xyz * throughput;
}

@compute @workgroup_size(32)
fn direct_stencil(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    stencil(group.x, lane, 32u);
}

@compute @workgroup_size(64)
fn direct_stencil_metal(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    stencil(group.x, lane, 64u);
}

fn stencil(row: u32, lane: u32, width: u32) {
    let stride = params.dispatch.z;
    let first = row * stride;
    let count = u32(receivers[first].rotation_2.w);
    var value = empty_light();
    var first_visibility = 0u;
    var other_visibility = 0u;
    var water_taps = 0u;
    for (var tap = lane; tap < count; tap += width) {
        let r = receivers[first + tap];
        visibility = 2166136261u;
        let attenuation = water_at(r.position_surface.xyz);
        let sample_light = direct(r.position_surface.xyz, r.origin.xyz, r.normal.xyz,
            attenuation / f32(count), true, params.sources, params.dispatch.w);
        water_taps += 1u;
        value = add_light(value, sample_light);
        if tap < width {
            first_visibility = visibility;
        } else {
            other_visibility = visibility;
        }
    }
    // Metal evaluates the upper half of an 8x8 footprint in parallel. Fold
    // it back into its original lanes before comparing visibility or reducing.
    if width == 64u && stride > 32u {
        if lane >= 32u {
            gathered[lane - 32u] = value;
            gathered_counts[lane - 32u] = vec4(first_visibility, fine_rect_rays, water_taps, counts.w);
        }
        workgroupBarrier();
        if lane < 32u && lane + 32u < count {
            let extra = gathered_counts[lane];
            value = add_light(value, gathered[lane]);
            other_visibility = extra.x;
            fine_rect_rays += extra.y;
            water_taps += extra.z;
            counts.w += extra.w;
        }
        workgroupBarrier();
    }
    if lane == 0u {
        gathered_counts[0].x = first_visibility;
    }
    workgroupBarrier();
    let baseline = gathered_counts[0].x;
    workgroupBarrier();
    let edge = u32((lane < count && first_visibility != baseline)
        || (lane + 32u < count && other_visibility != baseline));
    counts = vec4(fine_rect_rays, water_taps, edge, counts.w);
    reduce(value, lane);
    if lane == 0u {
        output[row] = gathered[0];
        atomicStore(&counters[row * 4u], gathered_counts[0].z);
        atomicStore(&counters[row * 4u + 1u], gathered_counts[0].w);
        atomicStore(&counters[row * 4u + 2u], gathered_counts[0].x);
        atomicStore(&counters[row * 4u + 3u], gathered_counts[0].y | 0x80000000u);
    }
}

struct BounceFrame {
    tangent: vec3<f32>,
    bitangent: vec3<f32>,
    rotation: vec2<f32>,
    inverse: f32,
}

fn bounce_frame(r: Receiver) -> BounceFrame {
    let n = r.normal.xyz;
    let sign_z = select(-1.0, 1.0, n.z >= 0.0);
    let a = -1.0 / (sign_z + n.z);
    let b = n.x * n.y * a;
    let tangent = vec3(1.0 + sign_z * n.x * n.x * a, sign_z * b, -sign_z * n.x);
    let bitangent = vec3(b, sign_z + n.y * n.y * a, -n.y);
    let first = select(r.rotation_01.xy, r.rotation_01.zw, params.dispatch.w == 1u);
    let rotation = select(first, r.rotation_2.xy, params.dispatch.w >= 2u);
    return BounceFrame(tangent, bitangent, rotation, 1.0 / f32(params.dispatch.z));
}

struct BounceTap {
    direction: vec3<f32>,
    radiance: vec3<f32>,
    switched: vec3<f32>,
    traced: vec4<u32>,
}

fn bounce_tap(r: Receiver, frame: BounceFrame, tap: u32) -> BounceTap {
    let local = scene[params.grid.w + tap].xyz;
    let x = local.x * frame.rotation.y - local.y * frame.rotation.x;
    let y = local.x * frame.rotation.x + local.y * frame.rotation.y;
    let direction = frame.tangent * x + frame.bitangent * y + r.normal.xyz * local.z;
    var other = vec3(0.0);
    let result = bounce_ray(r, direction, frame.inverse / local.z, &other);
    return BounceTap(direction, result, other, counts);
}

@compute @workgroup_size(32)
fn bounce(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let index = params.dispatch.x + group.x;
    let r = receivers[index];
    let frame = bounce_frame(r);
    var value = empty_light();
    var switched = empty_light();
    for (var tap = lane; tap < params.dispatch.z; tap += 32u) {
        let sample = bounce_tap(r, frame, tap);
        value = add_lobe(value, sample.radiance, sample.direction, r.normal.xyz);
        if params.window.y != 0u {
            switched = add_lobe(switched, sample.switched, sample.direction, r.normal.xyz);
        }
    }
    finish_bounce(index, lane, value, switched);
}

// A smaller receiver dispatch still leaves four serial ray gathers per lane
// on Full. Trace them independently, then fold in the original 32-lane order.
var<workgroup> bounce_taps: array<BounceTap, 128>;

@compute @workgroup_size(128)
fn bounce_metal(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let index = params.dispatch.x + group.x;
    let r = receivers[index];
    let frame = bounce_frame(r);
    var value = empty_light();
    var switched = empty_light();
    var traced = vec4(0u);
    for (var start = 0u; start < params.dispatch.z; start += 128u) {
        let live = min(128u, params.dispatch.z - start);
        if lane < live {
            counts = vec4(0u);
            bounce_taps[lane] = bounce_tap(r, frame, start + lane);
        }
        workgroupBarrier();
        if lane < 32u {
            for (var tap = lane; tap < live; tap += 32u) {
                let sample = bounce_taps[tap];
                value = add_lobe(value, sample.radiance, sample.direction, r.normal.xyz);
                if params.window.y != 0u {
                    switched = add_lobe(switched, sample.switched, sample.direction, r.normal.xyz);
                }
                traced += sample.traced;
            }
        }
        workgroupBarrier();
    }
    counts = traced;
    finish_bounce(index, lane, value, switched);
}

fn finish_bounce(index: u32, lane: u32, value: Light, switched: Light) {
    reduce(value, lane);
    if lane == 0u {
        // The unused w lane is read back with the RGB data. A per-order
        // stamp distinguishes stale ping-pong rows from completed black ones.
        var result = gathered[0];
        result.surface.w = f32(params.dispatch.w + 1u);
        output[index] = result;
        publish_counts(gathered_counts[0]);
        atomicAdd(&counters[8], 1u);
    }
    if params.window.y != 0u {
        // Finish reading the first reduction before reusing its scratch.
        workgroupBarrier();
        reduce(switched, lane);
        if lane == 0u {
            var result = gathered[0];
            result.surface.w = f32(params.dispatch.w + 1u);
            output[params.window.y + index] = result;
            atomicAdd(&counters[8], 1u);
        }
    }
}

fn reduce(value: Light, lane: u32) {
    if lane < 32u {
        gathered[lane] = value;
        gathered_counts[lane] = counts;
    }
    workgroupBarrier();
    for (var stride = 16u; stride > 0u; stride >>= 1u) {
        if lane < stride {
            gathered[lane] = add_light(gathered[lane], gathered[lane + stride]);
            gathered_counts[lane] += gathered_counts[lane + stride];
        }
        workgroupBarrier();
    }
}

fn publish_counts(value: vec4<u32>) {
    for (var i = 0u; i < 4u; i++) {
        let delta = value[i];
        let old = atomicAdd(&counters[i], delta);
        if old > old + delta {
            atomicAdd(&counters[i + 4u], 1u);
        }
    }
}

fn probe_ray(r: Receiver, direction: vec3<f32>, scale: f32) -> vec3<f32> {
    counts.x += 1u;
    let hit = closest(r.origin.xyz, direction);
    let throughput = blend_throughput(r.origin.xyz, direction, hit.distance);
    if hit.surface == MISS {
        counts.z += 1u;
        return select(vec3(0.0), params.sky.xyz * scale * r.attenuation.xyz * throughput, params.volume.z != 0u);
    }
    counts.y += 1u;
    let tri = triangle_at(hit.surface);
    let normal = surfaces[tri + 1u].xyz;
    if dot(direction, normal) >= 0.0 {
        return vec3(0.0);
    }
    let point = r.origin.xyz + direction * hit.distance;
    var radiance = reflected_at(point, hit, params.sources);
    if params.dimensions.w != 0u {
        var unused = vec3(0.0);
        radiance += cache_light(point, hit.surface, &unused);
    }
    return surfaces[tri + 5u].xyz * radiance * scale * r.attenuation.xyz * throughput;
}

fn legacy_box_entry(node: u32, origin: vec3<f32>, inverse: vec3<f32>) -> f32 {
    let record = params.dispatch.z + node * 2u;
    let a = (scene[record].xyz - origin) * inverse;
    let b = (scene[record + 1u].xyz - origin) * inverse;
    let low = min(a, b);
    let high = max(a, b);
    let entry = max(0.0, max(low.x, max(low.y, low.z)));
    return select(FAR, entry, entry <= min(high.x, min(high.y, high.z)));
}

fn legacy_precedes(candidate: vec4<u32>, incumbent: vec4<u32>,
    origin: vec3<f32>, inverse: vec3<f32>) -> bool {
    if candidate.z == incumbent.z {
        return candidate.w < incumbent.w;
    }
    // Find the first fork. The original tree visits the nearer child first,
    // with left winning equal slab entries and the original order within a leaf.
    var node = 0u;
    for (var depth = 0u; depth < PROBE_DEPTH; depth += 1u) {
        let word = depth / 32u;
        let shift = 31u - depth % 32u;
        let a = (candidate[word] >> shift) & 1u;
        let b = (incumbent[word] >> shift) & 1u;
        let record = params.dispatch.z + node * 2u;
        let left = bitcast<u32>(scene[record].w);
        let right = bitcast<u32>(scene[record + 1u].w);
        if a != b {
            let left_first = legacy_box_entry(left, origin, inverse)
                <= legacy_box_entry(right, origin, inverse);
            return (a == 0u) == left_first;
        }
        node = select(left, right, a != 0u);
    }
    return false;
}

fn nearest_probe_face(origin: vec3<f32>, direction: vec3<f32>) -> u32 {
    let inverse = select(direction, vec3(1.0e20), direction == vec3(0.0));
    var distance = FAR;
    var surface = MISS;
    var rank = vec4<u32>(0u);
    var query_state: ray_query;
    // Visit opaque and alpha candidates in the same query without committing an
    // intersection. Hardware candidate order cannot decide a coincident hit.
    rayQueryInitialize(&query_state, geometry,
        RayDesc(RAY_FLAG_FORCE_NO_OPAQUE, 0xffu, 0.0, FAR, origin, direction));
    while rayQueryProceed(&query_state) {
        let hit = rayQueryGetCandidateIntersection(&query_state);
        if hit.kind != RAY_QUERY_INTERSECTION_TRIANGLE || hit.t <= 0.0 || hit.t > distance {
            continue;
        }
        var candidate = MISS;
        if hit.geometry_index == 0u {
            candidate = bitcast<u32>(surfaces[params.materials.x + hit.primitive_index].x);
        } else {
            let base = material_base(hit);
            if !is_blend(base) && alpha_coverage(hit, base) >= surfaces[base + 2u].w {
                candidate = bitcast<u32>(surfaces[base].x);
            }
        }
        if candidate == MISS {
            continue;
        }
        let candidate_rank = bitcast<vec4<u32>>(scene[params.dispatch.w + candidate]);
        if legacy_box_entry(candidate_rank.z, origin, inverse) == FAR {
            continue;
        }
        if surface == MISS || hit.t < distance
            || legacy_precedes(candidate_rank, rank, origin, inverse) {
            distance = hit.t;
            surface = candidate;
            rank = candidate_rank;
        }
    }
    return surface;
}

fn probe_in_closed_solid(origin: vec3<f32>) -> bool {
    var outward = true;
    for (var axis = 0u; axis < 6u; axis += 1u) {
        var direction = vec3(0.0);
        direction[axis / 2u] = select(1.0, -1.0, axis % 2u != 0u);
        let surface = nearest_probe_face(origin, direction);
        if surface == MISS || dot(surfaces[triangle_at(surface) + 1u].xyz, direction) <= 0.0 {
            outward = false;
        }
    }
    return outward;
}

const PROBE_LEAF: u32 = 0x40000000u;
const PROBE_DEPTH: u32 = 40u;
const NEAR_CLEAR: u32 = 0u;
const NEAR_BLOCKED: u32 = 1u;
const NEAR_ERROR: u32 = 2u;

fn probe_dot(a: vec3<f32>, b: vec3<f32>) -> f32 {
    return fma(a.z, b.z, fma(a.y, b.y, a.x * b.x));
}

fn probe_length_squared(vector: vec3<f32>) -> f32 {
    return probe_dot(vector, vector);
}

fn probe_edge_ratio(numerator: f32, denominator: f32) -> f32 {
    if abs(denominator) <= 1.0e-12 {
        return 0.0;
    }
    return numerator / denominator;
}

// Preserve the CPU distance regions and denominator guards. A squared threshold
// keeps an exact contact inclusive on devices that approximate sqrt.
fn probe_triangle_distance_squared(point: vec3<f32>, a: vec3<f32>, b: vec3<f32>, c: vec3<f32>) -> f32 {
    let ab = b - a;
    let ac = c - a;
    let ap = point - a;
    let d1 = probe_dot(ab, ap);
    let d2 = probe_dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return probe_length_squared(ap);
    }
    let bp = point - b;
    let d3 = probe_dot(ab, bp);
    let d4 = probe_dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return probe_length_squared(bp);
    }
    let vc = fma(d1, d4, -(d3 * d2));
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return probe_length_squared(point - (a + ab * probe_edge_ratio(d1, d1 - d3)));
    }
    let cp = point - c;
    let d5 = probe_dot(ab, cp);
    let d6 = probe_dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return probe_length_squared(cp);
    }
    let vb = fma(d5, d2, -(d1 * d6));
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return probe_length_squared(point - (a + ac * probe_edge_ratio(d2, d2 - d6)));
    }
    let va = fma(d3, d6, -(d5 * d4));
    let bc_u = d4 - d3;
    let bc_v = d5 - d6;
    if va <= 0.0 && bc_u >= 0.0 && bc_v >= 0.0 {
        return probe_length_squared(point - (b + (c - b) * probe_edge_ratio(bc_u, bc_u + bc_v)));
    }
    let denominator = va + vb + vc;
    if abs(denominator) <= 1.0e-12 {
        return probe_length_squared(ap);
    }
    let closest = a + (ab * (vb / denominator) + ac * (vc / denominator));
    return probe_length_squared(point - closest);
}

fn probe_product_difference(a: f32, b: f32, c: f32, d: f32) -> f32 {
    let product = c * d;
    let rounded_error = fma(-c, d, product);
    return fma(a, b, -product) + rounded_error;
}

fn probe_cross(a: vec3<f32>, b: vec3<f32>) -> vec3<f32> {
    return vec3(
        probe_product_difference(a.y, b.z, a.z, b.y),
        probe_product_difference(a.z, b.x, a.x, b.z),
        probe_product_difference(a.x, b.y, a.y, b.x),
    );
}

fn probe_point_weights(point: vec3<f32>, a: vec3<f32>, b: vec3<f32>, c: vec3<f32>) -> vec4<f32> {
    let u = b - a;
    let v = c - a;
    let p = point - a;
    // Form the compensated cross products before normalizing. Dividing both
    // edges first can round two distinct endpoints to the same thin edge.
    let normal = probe_cross(u, v);
    let extent = abs(normal);
    let scale = max(extent.x, max(extent.y, extent.z));
    if !(scale > 0.0 && scale < bitcast<f32>(0x7f800000u)) {
        return vec4(0.0);
    }
    let direction = normal / scale;
    let area = probe_dot(normal, direction);
    let projection = vec2(probe_dot(probe_cross(p, v), direction),
        probe_dot(probe_cross(u, p), direction)) / area;
    if any((bitcast<vec2<u32>>(projection) & vec2(0x7f800000u)) == vec2(0x7f800000u)) {
        return vec4(0.0);
    }
    let weights = clamp(projection, vec2(0.0), vec2(1.0));
    let total = weights.x + weights.y;
    let sum = max(total, 1.0);
    return vec4(1.0 - total / sum, weights / sum, 1.0);
}

fn near_probe_leaf(first: u32, count: u32, point: vec3<f32>, radius_sq: f32) -> u32 {
    let surface_count = params.selected.y;
    if count == 0u || first >= surface_count || count > surface_count - first {
        return NEAR_ERROR;
    }
    for (var slot = first; slot < first + count; slot += 1u) {
        let record = params.grid.z + slot * 2u;
        let second = scene[record];
        let third = scene[record + 1u];
        let surface = bitcast<u32>(second.w);
        let material = bitcast<u32>(third.w);
        if surface >= surface_count {
            return NEAR_ERROR;
        }
        if material == 0u {
            continue;
        }
        let first_corner = surfaces[triangle_at(surface)].xyz;
        if !(probe_triangle_distance_squared(point, first_corner, second.xyz, third.xyz) <= radius_sq) {
            continue;
        }
        if material > 1u {
            let base = material - 2u;
            if base < params.materials.y || (base - params.materials.y) % 4u != 0u
                || (base - params.materials.y) / 4u >= params.materials.z
                || bitcast<u32>(surfaces[base].x) != surface {
                return NEAR_ERROR;
            }
            if is_blend(base) {
                continue;
            }
            // Alpha is sampled at the probe itself, even if it lies past a triangle edge.
            let weights = probe_point_weights(point, first_corner, second.xyz, third.xyz);
            if weights.w == 0.0 {
                return NEAR_ERROR;
            }
            if !(alpha_with_weights(weights.xyz, base) >= surfaces[base + 2u].w) {
                continue;
            }
        }
        return NEAR_BLOCKED;
    }
    return NEAR_CLEAR;
}

fn probe_span_fits(first: u32, count: u32, stride: u32, size: u32) -> bool {
    return first <= size && count <= (size - first) / stride;
}

fn probe_near_surface(point: vec3<f32>) -> u32 {
    let node_count = params.selected.x;
    let surface_count = params.selected.y;
    let radius = bitcast<f32>(params.selected.z);
    if node_count == 0u || surface_count == 0u || !(radius > 0.0 && radius < FAR)
        || !all(abs(point) < vec3(FAR))
        || !probe_span_fits(params.dispatch.z, node_count, 2u, arrayLength(&scene))
        || !probe_span_fits(params.grid.z, surface_count, 2u, arrayLength(&scene))
        || !probe_span_fits(params.surfaces.x, surface_count, 6u, arrayLength(&surfaces))
        || !probe_span_fits(params.materials.y, params.materials.z, 4u, arrayLength(&surfaces)) {
        return NEAR_ERROR;
    }
    let radius_sq = radius * radius;
    var pending: array<u32, PROBE_DEPTH>;
    var depth = 0u;
    var node = 0u;
    for (var visited = 0u; visited < node_count; visited += 1u) {
        let record = params.dispatch.z + node * 2u;
        let low = scene[record];
        let high = scene[record + 1u];
        let delta = max(vec3(0.0), max(low.xyz - point, point - high.xyz));
        let squared = delta * delta;
        if squared.x + squared.y + squared.z <= radius_sq {
            let first = bitcast<u32>(low.w);
            let tagged = bitcast<u32>(high.w);
            if (tagged & PROBE_LEAF) != 0u {
                let status = near_probe_leaf(first, tagged ^ PROBE_LEAF, point, radius_sq);
                if status != NEAR_CLEAR {
                    return status;
                }
            } else {
                if first <= node || tagged <= first || tagged >= node_count || depth >= PROBE_DEPTH {
                    return NEAR_ERROR;
                }
                pending[depth] = tagged;
                depth += 1u;
                node = first;
                continue;
            }
        }
        if depth == 0u {
            return NEAR_CLEAR;
        }
        depth -= 1u;
        node = pending[depth];
    }
    return NEAR_ERROR;
}

fn probe_geometry_clear(origin: vec3<f32>) -> bool {
    let near = probe_near_surface(origin);
    atomicAdd(&counters[3], 1u);
    if near == NEAR_ERROR {
        atomicAdd(&counters[5], 1u);
        return false;
    }
    if near == NEAR_BLOCKED {
        atomicAdd(&counters[4], 1u);
        return false;
    }
    let closed = probe_in_closed_solid(origin);
    atomicAdd(&counters[1], 6u);
    if closed {
        atomicAdd(&counters[2], 1u);
    }
    return !closed;
}

@compute @workgroup_size(64)
fn classify_probe_phase(@builtin(global_invocation_id) id: vec3<u32>,
    @builtin(local_invocation_index) lane: u32) {
    let count = params.dispatch.y;
    if id.x >= count {
        return;
    }
    let point = phase_candidates[params.dispatch.x + id.x];
    let room = bitcast<u32>(point.w);
    var placed = 0u;
    if room != 0u && probe_geometry_clear(point.xyz) {
        placed = room;
        atomicAdd(&counters[6], 1u);
    }
    phase_rooms[params.recovery.w + id.x] = placed;
    if lane == 0u {
        atomicAdd(&counters[0], min(64u, count - id.x));
    }
}

@compute @workgroup_size(64)
fn prepare_probe_activation(@builtin(global_invocation_id) id: vec3<u32>,
    @builtin(local_invocation_index) lane: u32) {
    let count = params.dispatch.y;
    if id.x >= count {
        return;
    }
    let receiver = receivers[params.dispatch.x + id.x];
    var eligible = receiver.rotation_2.w > 0.0;
    // A selected phase already ran both geometry checks at this exact lattice position.
    if eligible && params.selected.w == 0u {
        eligible = probe_geometry_clear(receiver.origin.xyz);
    }
    let attenuation = water_at(receiver.origin.xyz);
    if !all(attenuation >= vec3(0.0)) || !all(attenuation <= vec3(1.0)) {
        atomicAdd(&counters[5], 1u);
    }
    if eligible {
        atomicAdd(&counters[6], 1u);
    }
    if any(attenuation < vec3(1.0)) {
        atomicAdd(&counters[7], 1u);
    }
    probe_activation[params.recovery.w + id.x] = vec4(attenuation, select(0.0, 1.0, eligible));
    if lane == 0u {
        atomicAdd(&counters[0], min(64u, count - id.x));
    }
}

@compute @workgroup_size(32)
fn probe(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let index = params.dispatch.x + group.x;
    var r = receivers[index];
    let activation = probe_activation[index - params.dispatch.w];
    r.attenuation = vec4(activation.xyz, 0.0);
    let ambient_normal = vec3(0.0);
    let enabled = activation.w > 0.0;
    var value = empty_light();
    if enabled {
        let scale = 2.0 / f32(params.dispatch.z);
        for (var tap = lane; tap < params.dispatch.z; tap += 32u) {
            let direction = scene[params.grid.w + tap].xyz;
            value = add_lobe(value, probe_ray(r, direction, scale), direction, ambient_normal);
        }
    }
    finish_probe(index, r, enabled, value, lane);
}

// Bound serial traversal on Metal. Keep each 32-lane sum in tap order and
// preserve the single direct-light evaluation and coverage stamp per probe.
struct ProbeTap {
    radiance: vec3<f32>,
    traced: vec4<u32>,
}

var<workgroup> probe_taps: array<ProbeTap, 256>;

@compute @workgroup_size(256)
fn probe_metal(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let index = params.dispatch.x + group.x;
    var r = receivers[index];
    let activation = probe_activation[index - params.dispatch.w];
    r.attenuation = vec4(activation.xyz, 0.0);
    let enabled = activation.w > 0.0;
    let scale = 2.0 / f32(params.dispatch.z);
    var value = empty_light();
    var traced = vec4(0u);
    for (var start = 0u; start < params.dispatch.z; start += 256u) {
        let live = min(256u, params.dispatch.z - start);
        if enabled && lane < live {
            counts = vec4(0u);
            let direction = scene[params.grid.w + start + lane].xyz;
            let radiance = probe_ray(r, direction, scale);
            probe_taps[lane] = ProbeTap(radiance, counts);
        }
        workgroupBarrier();
        if enabled && lane < 32u {
            for (var tap = lane; tap < live; tap += 32u) {
                let direction = scene[params.grid.w + start + tap].xyz;
                let sample = probe_taps[tap];
                value = add_lobe(value, sample.radiance, direction, vec3(0.0));
                traced += sample.traced;
            }
        }
        workgroupBarrier();
    }
    counts = traced;
    finish_probe(index, r, enabled, value, lane);
}

fn finish_probe(index: u32, r: Receiver, enabled: bool, value: Light, lane: u32) {
    reduce(value, lane);
    if lane == 0u {
        counts = gathered_counts[0];
        let ambient_normal = vec3(0.0);
        var initial = empty_light();
        var selected = empty_light();
        if enabled && params.volume.w != 0u {
            initial = direct(r.origin.xyz, r.origin.xyz, ambient_normal, r.attenuation.xyz, false, params.sources, 0u);
            selected = direct(r.origin.xyz, r.origin.xyz, ambient_normal, r.attenuation.xyz, false, params.selected, 0u);
        }
        var combined = add_light(initial, gathered[0]);
        if enabled && any(r.rotation_01.xyz > vec3(0.0)) {
            let support = emitter_support(r.origin.xyz, r.origin.xyz, params.recovery.xy,
                params.recovery.z != 0u);
            let goal = r.rotation_01.xyz * r.attenuation.xyz * support;
            combined.irradiance += vec4(recover_color(combined.irradiance.xyz, goal), 0.0);
        }
        // A zero value in this padding lane means no probe output was written.
        combined.surface.w = 1.0;
        total[index - params.window.x] = combined;
        output[index - params.window.x] = selected;
        publish_counts(counts);
    }
}

fn compress_probe(value: Light) -> SurfaceTexel {
    // Preserve the channel order and neutral reserved axis of the saved format.
    var direction = vec3(0.0);
    direction += value.red.xyz;
    direction += value.green.xyz;
    direction += value.blue.xyz;
    return SurfaceTexel(vec4(value.irradiance.xyz, 0.5), vec4(direction, 0.5));
}

@compute @workgroup_size(64)
fn compress_probes(@builtin(global_invocation_id) id: vec3<u32>,
    @builtin(local_invocation_index) lane: u32) {
    let count = params.dispatch.y;
    if id.x >= count {
        return;
    }
    let source = params.dispatch.x + id.x;
    let destination = 2u * id.x;
    filtered[destination] = compress_probe(previous[source]);
    filtered[destination + 1u] = compress_probe(direct_tile[source]);
    if lane == 0u {
        atomicAdd(&counters[0], min(64u, count - id.x));
    }
}

fn sum_channels(color: vec3<f32>) -> f32 {
    return color.x + color.y + color.z;
}

fn scale_light(value: Light, gain: f32) -> Light {
    return Light(value.irradiance * gain, value.red * gain, value.green * gain,
        value.blue * gain, value.surface * gain);
}

fn taper(tap: FilterTap) -> Light {
    var value = empty_light();
    for (var i = 0u; i < 4u; i++) {
        value = add_light(value, scale_light(previous[tap.indices[i]], tap.weights[i]));
    }
    return value;
}

fn luminance(color: vec3<f32>) -> f32 {
    return color.x * 0.2126 + color.y * 0.7152 + color.z * 0.0722;
}

fn ordered_dot(a: vec3<f32>, b: vec3<f32>) -> f32 {
    return fma(a.z, b.z, fma(a.y, b.y, a.x * b.x));
}

fn light_at(texel: SurfaceTexel, normal: vec3<f32>) -> vec3<f32> {
    let irradiance = texel.irradiance.xyz;
    let mean = sum_channels(irradiance);
    let axis = texel.direction.xyz;
    let lobe = fma(2.0, max(0.0, ordered_dot(normal, axis)), -sqrt(ordered_dot(axis, axis)));
    if mean > 1.0e-6 {
        return max(vec3(0.0), fma(irradiance / mean, vec3(lobe), irradiance));
    }
    return max(vec3(0.0), irradiance);
}

fn surface_fit(value: Light, normal: vec3<f32>) -> SurfaceTexel {
    let direction = value.red.xyz + value.green.xyz + value.blue.xyz;
    let provisional = SurfaceTexel(vec4(value.irradiance.xyz, 0.5), vec4(direction, 0.5));
    let mean = sum_channels(value.irradiance.xyz);
    let goal = sum_channels(value.surface.xyz);
    let reconstructed = sum_channels(light_at(provisional, normal));
    let isotropic = SurfaceTexel(vec4(value.surface.xyz, 0.5), vec4(0.0, 0.0, 0.0, 0.5));
    if reconstructed <= max(0.0, mean / 1024.0) {
        return isotropic;
    }
    let fitted = SurfaceTexel(vec4(value.surface.xyz * mean / reconstructed, 0.5),
        vec4(direction * (goal / reconstructed), 0.5));
    if all(abs(light_at(fitted, normal) - value.surface.xyz)
        <= 1.0e-5 + 1.0e-4 * abs(value.surface.xyz)) {
        return fitted;
    }
    return isotropic;
}

@compute @workgroup_size(64)
fn denoise_surfaces(@builtin(global_invocation_id) lane: vec3<u32>) {
    if lane.x >= params.dispatch.y {
        return;
    }
    let index = params.dispatch.x + lane.x;
    let r = receivers[lane.x];
    var value = previous[index];
    let center = luminance(value.irradiance.xyz);
    var weight_sum = 1.0;
    for (var pair = 0u; pair < 4u; pair += 2u) {
        let positive = filter_taps[lane.x * 4u + pair];
        let negative = filter_taps[lane.x * 4u + pair + 1u];
        if positive.indices.x == MISS || negative.indices.x == MISS {
            continue;
        }
        if !visible_post(r.position_surface.xyz, positive.position.xyz)
            || !visible_post(r.position_surface.xyz, negative.position.xyz) {
            continue;
        }
        let a = taper(positive);
        let b = taper(negative);
        let delta = max(abs(luminance(a.irradiance.xyz) - center),
            abs(luminance(b.irradiance.xyz) - center));
        let weight = 1.0 / (1.0 + 8.0 * delta);
        weight_sum += 2.0 * weight;
        value = add_light(value, scale_light(a, weight));
        value = add_light(value, scale_light(b, weight));
    }
    value = add_light(scale_light(value, 1.0 / weight_sum), direct_tile[lane.x]);
    let texel = surface_fit(value, r.normal.xyz);
    if !all(abs(light_at(texel, r.normal.xyz) - value.surface.xyz)
        <= 1.0e-5 + 1.0e-4 * abs(value.surface.xyz)) {
        atomicAdd(&counters[0], 1u);
    }
    filtered[index] = texel;
    atomicAdd(&counters[1], counts.w);
    atomicAdd(&counters[4], 1u);
}

fn recovery_visibility(origin: vec3<f32>, endpoint: vec3<f32>) -> f32 {
    let forward = segment_visibility(origin, endpoint, true, true);
    if forward <= 0.0 {
        return 0.0;
    }
    let delta = origin - endpoint;
    let distance = length(delta);
    let minimum = AIR_OFFSET * max(distance, magnitude(endpoint));
    if distance <= minimum {
        return forward;
    }
    // Confirm the same trimmed segment from the emitter end. This catches
    // direction-sensitive misses without applying alpha transmission twice.
    counts.w += 1u;
    let blocker = solid_hit(endpoint, delta / distance,
        RAY_FLAG_TERMINATE_ON_FIRST_HIT, minimum, distance);
    return select(forward, 0.0, blocker.kind == RAY_QUERY_INTERSECTION_TRIANGLE
        && blocker.t > minimum && blocker.t < distance);
}

fn emitter_support(point: vec3<f32>, origin: vec3<f32>, sources: vec2<u32>, empty: bool) -> f32 {
    if empty {
        return 1.0;
    }
    var best = 0.0;
    for (var i = 0u; i < sources.y; i++) {
        let base = sources.x + 12u * i;
        let center = scene[base];
        let limits = scene[base + 2u];
        let delta = point - center.xyz;
        let directional = bitcast<u32>(limits.w) != 0u;
        let distance = select(length(delta),
            length(max(abs(delta.xz) - limits.xy, vec2(0.0))), directional);
        let t = distance / center.w;
        if t >= 1.0 {
            continue;
        }
        let remaining = 1.0 - t;
        let mode = bitcast<u32>(limits.z);
        var falloff = remaining * remaining * fma(2.0, t, 1.0);
        if mode == 1u {
            falloff = remaining;
        } else if mode == 2u {
            falloff = 1.0;
        }
        if falloff <= best {
            continue;
        }
        var transmitted = 0.0;
        var total_taps = 0u;
        for (var tap = 0u; tap < 9u; tap++) {
            let sample_point = scene[base + 3u + tap];
            if sample_point.w <= 0.0 {
                break;
            }
            total_taps += 1u;
            if distance_squared(sample_point.xyz, point) > 1.0e-12 {
                transmitted += recovery_visibility(origin, sample_point.xyz);
            }
        }
        best = max(best, falloff * (transmitted / f32(max(total_taps, 1u))));
    }
    return best;
}

fn distance_squared(a: vec3<f32>, b: vec3<f32>) -> f32 {
    let delta = a - b;
    return dot(delta, delta);
}

fn recover_channel(current: f32, goal: f32) -> f32 {
    if goal <= 0.0 {
        return 0.0;
    }
    let remaining = max(0.0, 1.0 - 0.25 * (current / goal));
    return goal * remaining * remaining;
}

fn recover_color(current: vec3<f32>, goal: vec3<f32>) -> vec3<f32> {
    return vec3(recover_channel(current.x, goal.x), recover_channel(current.y, goal.y),
        recover_channel(current.z, goal.z));
}

@compute @workgroup_size(64)
fn recover_surfaces(@builtin(global_invocation_id) lane: vec3<u32>) {
    if lane.x >= params.dispatch.y {
        return;
    }
    let index = params.dispatch.x + lane.x;
    let goal = scene[params.grid.z + index].xyz;
    if all(goal <= vec3(0.0)) {
        return;
    }
    atomicAdd(&counters[5], 1u);
    let r = receivers[lane.x];
    let support = emitter_support(r.position_surface.xyz, r.origin.xyz, params.sources.xy,
        params.volume.x != 0u);
    var texel = filtered[index];
    let current = light_at(texel, r.normal.xyz);
    let lift = recover_color(current, goal * r.attenuation.xyz * support);
    let added = sum_channels(lift);
    if added > 0.0 {
        let mean = sum_channels(texel.irradiance.xyz) + added;
        let light = sum_channels(current) + added;
        texel.irradiance = vec4((current + lift) * (mean / light), 0.5);
        filtered[index] = texel;
        atomicAdd(&counters[3], 1u);
    }
    atomicAdd(&counters[2], counts.w);
}
