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
    dispatch: vec4<u32>, // first receiver, count, samples, order
    surfaces: vec4<u32>, // triangles, charts, surface ranges, chart indices
    sources: vec4<u32>,  // local lights, local count, global lights, global count
    grid: vec4<u32>,     // cell ranges, representatives, primitive mapping, directions
    dimensions: vec4<u32>,
    volume: vec4<u32>,   // water records, water count, sky enabled, ray flags
    min_cell: vec4<f32>,
    sky: vec4<f32>,
    selected: vec4<u32>,
    recovery: vec4<u32>, // always-on sources, count, scene without emitters
}

struct Hit {
    surface: u32,
    distance: f32,
    uv: vec2<f32>,
}

@group(0) @binding(0) var geometry: acceleration_structure;
@group(0) @binding(1) var<storage, read> receivers: array<Receiver>;
@group(0) @binding(2) var<storage, read> scene: array<vec4<f32>>;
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

// Per-lane counts incur only one atomic update per receiver and category.
var<private> counts: vec4<u32>;
var<private> visibility: u32;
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

fn closest(origin: vec3<f32>, direction: vec3<f32>) -> Hit {
    var ray: ray_query;
    rayQueryInitialize(&ray, geometry, RayDesc(0u, 0xffu, 0.0, FAR, origin, direction));
    let progressed = rayQueryProceed(&ray);
    let hit = rayQueryGetCommittedIntersection(&ray);
    if hit.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit.t > 0.0 {
        return Hit(bitcast<u32>(scene[params.grid.z + hit.primitive_index].x), hit.t, hit.barycentrics);
    }
    return Hit(MISS, FAR, vec2(0.0));
}

fn occluded(origin: vec3<f32>, direction: vec3<f32>, limit: f32) -> bool {
    var ray: ray_query;
    rayQueryInitialize(&ray, geometry,
        RayDesc(RAY_FLAG_TERMINATE_ON_FIRST_HIT, 0xffu, 0.0, limit, origin, direction));
    let progressed = rayQueryProceed(&ray);
    let hit = rayQueryGetCommittedIntersection(&ray);
    return hit.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit.t > 0.0 && hit.t < limit;
}

fn visible(origin: vec3<f32>, endpoint: vec3<f32>) -> bool {
    return visible_segment(origin, endpoint, false);
}

fn visible_post(origin: vec3<f32>, endpoint: vec3<f32>) -> bool {
    return visible_segment(origin, endpoint, true);
}

fn visible_segment(origin: vec3<f32>, endpoint: vec3<f32>, check_contact: bool) -> bool {
    let delta = endpoint - origin;
    let distance = length(delta);
    let limit = distance - AIR_OFFSET * max(distance, magnitude(endpoint));
    if limit <= 0.0 {
        return true;
    }
    let direction = delta / distance;
    counts.w += 1u;
    if occluded(origin, direction, limit) {
        return false;
    }
    if check_contact {
        counts.w += 1u;
        return !origin_contact(origin, direction, limit);
    }
    return true;
}

fn origin_contact(origin: vec3<f32>, direction: vec3<f32>, limit: f32) -> bool {
    // The CPU accepts a zero-distance front-face hit. Hardware can omit that
    // contact entirely when a sill or join starts exactly on a second plane.
    // Move the launch point back, then test only the float-rounding interval
    // around the original origin. The receive-side offset still clears its
    // own face, and a nearby backface cannot hide a front-facing contact.
    let point_scale = magnitude(origin);
    let tolerance = EPS * point_scale;
    let launch = fma(-direction, vec3(AIR_OFFSET * point_scale), origin);
    let distance_to_origin = dot(origin - launch, direction);
    var ray: ray_query;
    rayQueryInitialize(&ray, geometry,
        RayDesc(RAY_FLAG_TERMINATE_ON_FIRST_HIT | RAY_FLAG_CULL_BACK_FACING, 0xffu,
            max(0.0, distance_to_origin - tolerance),
            distance_to_origin + min(tolerance, limit), launch, direction));
    let progressed = rayQueryProceed(&ray);
    let hit = rayQueryGetCommittedIntersection(&ray);
    return hit.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit.front_face;
}

fn water_at(point: vec3<f32>) -> vec3<f32> {
    var transmission = vec3(1.0);
    for (var i = 0u; i < params.volume.y; i++) {
        let body = params.volume.x + 3u * i;
        let box = scene[body];
        let depth = scene[body + 1u];
        let footprint = point.xz;
        if point.y > depth.x || any(footprint < box.xz) || any(footprint > box.yw) {
            continue;
        }
        if depth.z > 0.0 {
            let delta = footprint - (box.xz + box.yw) * 0.5;
            if fma(delta.x, delta.x, delta.y * delta.y) >= depth.z * depth.z {
                continue;
            }
        }
        let reach = clamp(depth.x - point.y, 0.0, max(depth.x - depth.y, 0.0));
        transmission *= exp(-scene[body + 2u].xyz * reach);
    }
    return transmission;
}

fn mark_visibility(clear: bool, tap: u32) {
    visibility = (visibility ^ (tap * 2u + u32(clear))) * 16777619u;
}

fn direct(point: vec3<f32>, origin: vec3<f32>, normal: vec3<f32>,
    attenuation: vec3<f32>, track: bool, sources: vec4<u32>) -> Light {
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
                mark_visibility(false, 9u * i + 2u);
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
        for (var tap = 0u; tap < 9u; tap++) {
            let sample = scene[base + 3u + tap];
            if sample.w <= 0.0 {
                break;
            }
            let delta = sample.xyz - point;
            let d = length(delta);
            if d <= 0.000001 {
                if track {
                    mark_visibility(visible(origin, sample.xyz), 9u * i + tap);
                }
                continue;
            }
            let direction = delta / d;
            let emission = select(1.0, max(direction.y, 0.0), directional);
            let contributes = emission > 0.0 && (track || all(normal == vec3(0.0)) || dot(direction, normal) > 0.0);
            if !track && !contributes {
                continue;
            }
            let clear = visible(origin, sample.xyz);
            if track {
                mark_visibility(clear, 9u * i + tap);
            }
            if contributes && clear {
                value = add_lobe(value, color.xyz * (color.w * falloff) * emission
                    * sample.w * attenuation, direction, normal);
            }
        }
    }
    for (var i = 0u; i < sources.w; i++) {
        let at = sources.z + 2u * i;
        let direction = scene[at];
        var clear = true;
        if direction.w != 0.0 {
            counts.w += 1u;
            clear = !occluded(origin, direction.xyz, FAR);
        }
        if track {
            mark_visibility(clear, 9u * sources.y + i);
        }
        if clear {
            value = add_lobe(value, scene[at + 1u].xyz * attenuation, direction.xyz, normal);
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
    let normal = scene[a + 1u].xyz;
    if any(abs(normal - scene[b + 1u].xyz) > vec3(8.0 * EPS)) {
        return false;
    }
    let p = scene[a].xyz;
    let q = scene[b].xyz;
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

fn chart_light(point: vec3<f32>, surface: u32, normal: vec3<f32>, endpoint: vec3<f32>) -> vec4<f32> {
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
                weight_sum += w;
            }
        }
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

fn cache_light(point: vec3<f32>, surface: u32) -> vec3<f32> {
    let triangle = triangle_at(surface);
    let normal = scene[triangle + 1u].xyz;
    let chart = chart_light(point, surface, normal, air_side(point, normal));
    if chart.w != 0.0 {
        return chart.xyz;
    }
    let projected = point - normal * dot(point - scene[triangle].xyz, normal);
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
                weight += w;
            }
        }
    }
    if weight > 0.0 {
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
        return previous[closest_receiver].surface.xyz;
    }
    return vec3(0.0);
}

fn reflected_at(point: vec3<f32>, hit: Hit) -> vec3<f32> {
    let tri = triangle_at(hit.surface);
    let normal = scene[tri + 1u].xyz;
    let bary = vec3(1.0 - hit.uv.x - hit.uv.y, hit.uv);
    let interpolated = scene[tri + 2u].xyz * bary.x + scene[tri + 3u].xyz * bary.y
        + scene[tri + 4u].xyz * bary.z;
    let shading = select(normal, normalize(interpolated), dot(interpolated, interpolated) > 1.0e-12);
    let origin = air_side(point, normal);
    return direct(origin, origin, shading, water_at(origin), false, params.sources).surface.xyz;
}

fn bounce_ray(r: Receiver, direction: vec3<f32>, scale: f32) -> vec3<f32> {
    let surface = bitcast<u32>(r.position_surface.w);
    var geometric = r.normal.xyz;
    if surface != MISS {
        geometric = scene[triangle_at(surface) + 1u].xyz;
    }
    if dot(direction, geometric) <= 0.0 {
        return vec3(0.0);
    }
    counts.x += 1u;
    let hit = closest(r.origin.xyz, direction);
    if hit.surface == MISS {
        counts.z += 1u;
        return select(vec3(0.0), params.sky.xyz * scale * r.attenuation.xyz,
            params.volume.z != 0u && params.dispatch.w == 0u);
    }
    counts.y += 1u;
    let tri = triangle_at(hit.surface);
    let normal = scene[tri + 1u].xyz;
    if dot(direction, normal) >= 0.0 {
        return vec3(0.0);
    }
    let point = r.origin.xyz + direction * hit.distance;
    var radiance = vec3(0.0);
    if params.dispatch.w == 0u {
        radiance = reflected_at(point, hit);
    } else {
        radiance = cache_light(point, hit.surface);
    }
    return scene[tri + 5u].xyz * radiance * scale * r.attenuation.xyz;
}

@compute @workgroup_size(32)
fn direct_stencil(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let stride = params.dispatch.z;
    let first = group.x * stride;
    let count = u32(receivers[first].rotation_2.w);
    var value = empty_light();
    var first_visibility = 0u;
    var other_visibility = 0u;
    for (var tap = lane; tap < count; tap += 32u) {
        let r = receivers[first + tap];
        visibility = 2166136261u;
        let sample_light = direct(r.position_surface.xyz, r.origin.xyz, r.normal.xyz,
            r.attenuation.xyz / f32(count), true, params.sources);
        value = add_light(value, sample_light);
        if tap < 32u {
            first_visibility = visibility;
        } else {
            other_visibility = visibility;
        }
    }
    gathered[lane] = value;
    gathered_counts[lane] = vec4(first_visibility, other_visibility, 0u, counts.w);
    workgroupBarrier();
    let baseline = gathered_counts[0].x;
    workgroupBarrier();
    gathered_counts[lane].z = u32((lane < count && first_visibility != baseline)
        || (lane + 32u < count && other_visibility != baseline));
    workgroupBarrier();
    for (var half = 16u; half > 0u; half >>= 1u) {
        if lane < half {
            gathered[lane] = add_light(gathered[lane], gathered[lane + half]);
            gathered_counts[lane].z += gathered_counts[lane + half].z;
            gathered_counts[lane].w += gathered_counts[lane + half].w;
        }
        workgroupBarrier();
    }
    if lane == 0u {
        output[group.x] = gathered[0];
        atomicStore(&counters[group.x * 2u], gathered_counts[0].z);
        atomicStore(&counters[group.x * 2u + 1u], gathered_counts[0].w);
    }
}

@compute @workgroup_size(32)
fn bounce(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let r = receivers[params.dispatch.x + group.x];
    let n = r.normal.xyz;
    let sign_z = select(-1.0, 1.0, n.z >= 0.0);
    let a = -1.0 / (sign_z + n.z);
    let b = n.x * n.y * a;
    let tangent = vec3(1.0 + sign_z * n.x * n.x * a, sign_z * b, -sign_z * n.x);
    let bitangent = vec3(b, sign_z + n.y * n.y * a, -n.y);
    let first = select(r.rotation_01.xy, r.rotation_01.zw, params.dispatch.w == 1u);
    let rotation = select(first, r.rotation_2.xy, params.dispatch.w >= 2u);
    let inverse = 1.0 / f32(params.dispatch.z);
    var value = empty_light();
    for (var tap = lane; tap < params.dispatch.z; tap += 32u) {
        let local = scene[params.grid.w + tap].xyz;
        let x = local.x * rotation.y - local.y * rotation.x;
        let y = local.x * rotation.x + local.y * rotation.y;
        let direction = tangent * x + bitangent * y + n * local.z;
        value = add_lobe(value, bounce_ray(r, direction, inverse / local.z), direction, n);
    }
    reduce(value, lane);
    if lane == 0u {
        let index = params.dispatch.x + group.x;
        output[index] = gathered[0];
        total[index] = add_light(total[index], gathered[0]);
        publish_counts(gathered_counts[0]);
    }
}

fn reduce(value: Light, lane: u32) {
    gathered[lane] = value;
    gathered_counts[lane] = counts;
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
    if hit.surface == MISS {
        counts.z += 1u;
        return select(vec3(0.0), params.sky.xyz * scale * r.attenuation.xyz, params.volume.z != 0u);
    }
    counts.y += 1u;
    let tri = triangle_at(hit.surface);
    let normal = scene[tri + 1u].xyz;
    if dot(direction, normal) >= 0.0 {
        return vec3(0.0);
    }
    let point = r.origin.xyz + direction * hit.distance;
    var radiance = reflected_at(point, hit);
    if params.dimensions.w != 0u {
        radiance += cache_light(point, hit.surface);
    }
    return scene[tri + 5u].xyz * radiance * scale * r.attenuation.xyz;
}

@compute @workgroup_size(32)
fn probe(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let index = params.dispatch.x + group.x;
    let r = receivers[index];
    let ambient_normal = vec3(0.0);
    let enabled = r.rotation_2.w > 0.0;
    var value = empty_light();
    if enabled {
        let scale = 2.0 / f32(params.dispatch.z);
        for (var tap = lane; tap < params.dispatch.z; tap += 32u) {
            let direction = scene[params.grid.w + tap].xyz;
            value = add_lobe(value, probe_ray(r, direction, scale), direction, ambient_normal);
        }
    }
    reduce(value, lane);
    if lane == 0u {
        counts = gathered_counts[0];
        var initial = empty_light();
        var selected = empty_light();
        if enabled && params.volume.w != 0u {
            initial = direct(r.origin.xyz, r.origin.xyz, ambient_normal, r.attenuation.xyz, false, params.sources);
            selected = direct(r.origin.xyz, r.origin.xyz, ambient_normal, r.attenuation.xyz, false, params.selected);
        }
        var combined = add_light(initial, gathered[0]);
        if enabled && any(r.rotation_01.xyz > vec3(0.0)) {
            let support = emitter_support(r.origin.xyz, r.origin.xyz, params.recovery.xy,
                params.recovery.z != 0u);
            let goal = r.rotation_01.xyz * r.attenuation.xyz * support;
            combined.irradiance += vec4(recover_color(combined.irradiance.xyz, goal), 0.0);
        }
        total[index] = combined;
        output[index] = selected;
        publish_counts(counts);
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
    let r = receivers[index];
    var value = previous[index];
    let center = luminance(value.irradiance.xyz);
    var weight_sum = 1.0;
    for (var pair = 0u; pair < 4u; pair += 2u) {
        let positive = filter_taps[index * 4u + pair];
        let negative = filter_taps[index * 4u + pair + 1u];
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
    value = add_light(scale_light(value, 1.0 / weight_sum), previous[params.grid.w + index]);
    let texel = surface_fit(value, r.normal.xyz);
    if !all(abs(light_at(texel, r.normal.xyz) - value.surface.xyz)
        <= 1.0e-5 + 1.0e-4 * abs(value.surface.xyz)) {
        atomicAdd(&counters[0], 1u);
    }
    filtered[index] = texel;
    atomicAdd(&counters[1], counts.w);
    atomicAdd(&counters[4], 1u);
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
        var visible_taps = 0u;
        var total_taps = 0u;
        for (var tap = 0u; tap < 9u; tap++) {
            let sample_point = scene[base + 3u + tap];
            if sample_point.w <= 0.0 {
                break;
            }
            total_taps += 1u;
            if visible_post(origin, sample_point.xyz) && distance_squared(sample_point.xyz, point) > 1.0e-12 {
                visible_taps += 1u;
            }
        }
        best = max(best, falloff * (f32(visible_taps) / f32(max(total_taps, 1u))));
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
    let r = receivers[index];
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
