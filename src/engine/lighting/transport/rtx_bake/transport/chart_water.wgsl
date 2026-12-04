
@group(0) @binding(14) var<storage, read> chart_water_positions: array<vec4<f32>>;
@group(0) @binding(15) var<storage, read_write> chart_water_output: array<vec4<f32>>;

@compute @workgroup_size(64)
fn prepare_chart_water(@builtin(global_invocation_id) id: vec3<u32>,
    @builtin(local_invocation_index) lane: u32) {
    let first = params.dispatch.x;
    let count = params.dispatch.y;
    let output = params.dispatch.z;
    let water = params.volume.x;
    if count > 16384u || first > arrayLength(&chart_water_positions)
        || count > arrayLength(&chart_water_positions) - first
        || output > arrayLength(&chart_water_output)
        || count > arrayLength(&chart_water_output) - output
        || water > arrayLength(&scene) || params.volume.y > (arrayLength(&scene) - water) / 3u {
        if id.x == 0u {
            atomicAdd(&counters[2], 1u);
        }
        return;
    }
    if id.x >= count {
        return;
    }
    let position = chart_water_positions[first + id.x].xyz;
    let attenuation = water_at(position);
    if any((bitcast<vec3<u32>>(position) & vec3(0x7f800000u)) == vec3(0x7f800000u))
        || !all(attenuation >= vec3(0.0)) || !all(attenuation <= vec3(1.0)) {
        atomicAdd(&counters[2], 1u);
    } else {
        chart_water_output[output + id.x] = vec4(attenuation, 1.0);
        if any(attenuation < vec3(1.0)) {
            atomicAdd(&counters[1], 1u);
        }
    }
    if lane == 0u {
        atomicAdd(&counters[0], min(64u, count - id.x));
    }
}
