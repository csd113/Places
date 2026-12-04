// Ordered wall-shadow visibility for one bounded candidate window.
const WALL_WINDOW_CANDIDATES: u32 = 16u;
const WALL_FOOTPRINT_ROWS: u32 = 36u;
const WALL_STAGE_BUDGET: u32 = 32768u;

struct WallShadowCandidate {
    endpoint: vec4<f32>,
    rows: vec4<u32>,
}

struct WallShadowReceipt {
    prefix: vec4<u32>, // charged candidates, visibility segments, winning window ordinal, fault
    evidence: vec4<u32>, // min/max visibility bits, underlying shared queries, reserved
}

@group(0) @binding(14) var<storage, read> wall_candidates: array<WallShadowCandidate>;
@group(0) @binding(15) var<storage, read> wall_origins: array<vec4<f32>>;
@group(0) @binding(16) var<storage, read_write> wall_receipt: WallShadowReceipt;
@group(0) @binding(17) var<uniform> wall_window: vec4<u32>;

fn wall_finite(point: vec3<f32>) -> bool {
    return !any((bitcast<vec3<u32>>(point) & vec3(0x7f800000u)) == vec3(0x7f800000u));
}

fn wall_write(candidates: u32, segments: u32, winner: u32, fault: u32, span: vec2<f32>) {
    wall_receipt = WallShadowReceipt(vec4(candidates, segments, winner, fault),
        vec4(bitcast<vec2<u32>>(span), counts.w, 0u));
}

fn wall_window_fault(first: u32, count: u32) -> u32 {
    let candidate_size = arrayLength(&wall_candidates);
    if count > WALL_WINDOW_CANDIDATES || first > candidate_size
        || count > candidate_size - first || wall_window.z > WALL_STAGE_BUDGET
        || wall_window.w > WALL_STAGE_BUDGET {
        return 1u;
    }

    let origin_size = arrayLength(&wall_origins);
    var next_origin = 0u;
    for (var candidate = 0u; candidate < count; candidate += 1u) {
        let entry = wall_candidates[first + candidate];
        let origin = entry.rows.x;
        let rows = entry.rows.y;
        if rows > WALL_FOOTPRINT_ROWS || origin > origin_size || rows > origin_size - origin
            || (candidate != 0u && origin != next_origin) || any(entry.rows.zw != vec2(0u))
            || !wall_finite(entry.endpoint.xyz) {
            return 2u;
        }
        for (var row = 0u; row < rows; row += 1u) {
            let point = wall_origins[origin + row].xyz;
            let delta = entry.endpoint.xyz - point;
            // Also reject finite inputs whose squared segment length overflows.
            if !wall_finite(point) || (bitcast<u32>(dot(delta, delta)) & 0x7f800000u) == 0x7f800000u {
                return 3u;
            }
        }
        next_origin = origin + rows;
    }
    return 0u;
}

@compute @workgroup_size(1)
fn wall_shadow_prefix(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id != vec3(0u)) {
        return;
    }
    counts = vec4(0u);

    let first = wall_window.x;
    let window = wall_window.y;
    let fault = wall_window_fault(first, window);
    var last_span = vec2(1.0, 0.0);
    if fault != 0u {
        wall_write(0u, 0u, MISS, fault, last_span);
        return;
    }

    let candidate_cap = min(window, wall_window.z);
    let ray_cap = wall_window.w;
    var candidates = 0u;
    var segments = 0u;
    while candidates < candidate_cap && segments < ray_cap {
        let ordinal = candidates;
        let entry = wall_candidates[first + ordinal];
        candidates += 1u;

        var span = vec2(1.0, 0.0);
        for (var row = 0u; row < entry.rows.y && segments < ray_cap; row += 1u) {
            let point = wall_origins[entry.rows.x + row].xyz;
            let throughput = segment_visibility(point, entry.endpoint.xyz, false, true);
            if !(throughput >= 0.0 && throughput <= 1.0)
                || (bitcast<u32>(throughput) & 0x7f800000u) == 0x7f800000u {
                wall_write(0u, 0u, MISS, 4u, vec2(1.0, 0.0));
                return;
            }
            segments += 1u;
            span = vec2(min(span.x, throughput), max(span.y, throughput));
            last_span = span;
            if span.y - span.x >= 0.25 {
                wall_write(candidates, segments, ordinal, 0u, span);
                return;
            }
        }
    }
    wall_write(candidates, segments, MISS, 0u, last_span);
}
