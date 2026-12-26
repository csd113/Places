// A completed six-face view and the last published chain are immutable for
// this dispatch. Hardware cube filtering crosses face boundaries for every tap.
@group(0) @binding(0) var source: texture_cube<f32>;
@group(0) @binding(1) var linear: sampler;
@group(0) @binding(2) var previous: texture_2d_array<f32>;
@group(0) @binding(3) var output_mip: texture_storage_2d_array<rgba16float, write>;
@group(0) @binding(4) var<uniform> mip: vec4<u32>; // level, levels, taps, edge
@group(0) @binding(5) var<uniform> blend: vec4<f32>;

const FACE_DIR = array<vec3<f32>, 6>(
    vec3(1.0, 0.0, 0.0), vec3(-1.0, 0.0, 0.0),
    vec3(0.0, 1.0, 0.0), vec3(0.0, -1.0, 0.0),
    vec3(0.0, 0.0, 1.0), vec3(0.0, 0.0, -1.0),
);
const FACE_UP = array<vec3<f32>, 6>(
    vec3(0.0, -1.0, 0.0), vec3(0.0, -1.0, 0.0),
    vec3(0.0, 0.0, 1.0), vec3(0.0, 0.0, -1.0),
    vec3(0.0, -1.0, 0.0), vec3(0.0, -1.0, 0.0),
);

fn face_direction(face: u32, uv: vec2<f32>) -> vec3<f32> {
    return normalize(FACE_DIR[face] + cross(FACE_DIR[face], FACE_UP[face]) * uv.x
        + FACE_UP[face] * uv.y);
}

fn cone(direction: vec3<f32>, roughness: f32, taps: u32) -> vec4<f32> {
    let absolute = abs(direction);
    var helper = vec3(0.0, 0.0, 1.0);
    if absolute.x <= absolute.y && absolute.x <= absolute.z {
        helper = vec3(1.0, 0.0, 0.0);
    } else if absolute.y <= absolute.z {
        helper = vec3(0.0, 1.0, 0.0);
    }
    let right = normalize(cross(direction, helper));
    let up = normalize(cross(right, direction));
    let cap_cos = cos(1.5707963267948966 * roughness);
    let exponent = clamp(2.0 / fma(roughness, roughness, 0.001) - 2.0, 0.5, 2048.0);
    var total = vec4(0.0);
    var weight_total = 0.0;
    for (var tap = 0u; tap < taps; tap += 1u) {
        let cos_theta = fma(-f32(tap) / f32(taps), 1.0 - cap_cos, 1.0);
        let sin_theta = sqrt(max(0.0, fma(cos_theta, -cos_theta, 1.0)));
        let phi = 2.399963229728653 * f32(tap);
        let tangent = right * (sin_theta * cos(phi)) + up * (sin_theta * sin(phi));
        let ray = fma(direction, vec3(cos_theta), tangent);
        let weight = pow(max(dot(direction, ray), 0.0), exponent);
        if weight > 0.0 {
            total = fma(vec4(weight), textureSampleLevel(source, linear, ray, 0.0), total);
            weight_total += weight;
        }
    }
    return total / weight_total;
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if max(id.x, id.y) >= mip.w { return; }
    let uv = (vec2<f32>(id.xy) + 0.5) * (2.0 / f32(mip.w)) - 1.0;
    let direction = face_direction(id.z, uv);
    var radiance: vec4<f32>;
    if mip.x == 0u {
        radiance = textureSampleLevel(source, linear, direction, 0.0);
    } else {
        radiance = cone(direction, f32(mip.x) / f32(mip.y - 1u), mip.z);
    }
    if blend.x > 0.0 {
        let old = textureLoad(previous, vec2<i32>(id.xy), i32(id.z), i32(mip.x));
        radiance = mix(radiance, old, blend.x);
    }
    textureStore(output_mip, vec2<i32>(id.xy), i32(id.z), clamp(radiance, vec4(0.0), vec4(65504.0)));
}
