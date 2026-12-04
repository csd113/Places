// Keep the CPU probe cone and cross-face corner ownership in reflection_probe.rs
// in sync with these formulas.
struct Mip {
    offset: u32,
    edge: u32,
    level: u32,
    levels: u32,
}

@group(0) @binding(0) var source: texture_2d_array<f32>;
@group(0) @binding(1) var<storage, read_write> pixels: array<vec2<u32>>;
@group(0) @binding(2) var<uniform> mip: Mip;
@group(0) @binding(3) var<storage, read_write> coverage: array<atomic<u32>>;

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

struct FaceUv {
    face: u32,
    uv: vec2<f32>,
}

fn face_uv(direction: vec3<f32>) -> FaceUv {
    let absolute = abs(direction);
    var face: u32;
    if absolute.x >= absolute.y && absolute.x >= absolute.z {
        face = select(1u, 0u, direction.x >= 0.0);
    } else if absolute.y >= absolute.z {
        face = select(3u, 2u, direction.y >= 0.0);
    } else {
        face = select(5u, 4u, direction.z >= 0.0);
    }
    let forward = FACE_DIR[face];
    let up = FACE_UP[face];
    return FaceUv(face, vec2(dot(direction, cross(forward, up)), dot(direction, up))
        / dot(direction, forward));
}

fn sample_direction(direction: vec3<f32>, edge: f32) -> vec4<f32> {
    let mapped = face_uv(direction);
    let coords = fma(mapped.uv + 1.0, vec2(0.5 * edge), vec2(-0.5));
    let base = floor(coords);
    let frac = coords - base;
    var total = vec4(0.0);
    for (var x = 0u; x < 2u; x += 1u) {
        for (var y = 0u; y < 2u; y += 1u) {
            let corners = vec2(f32(x), f32(y));
            let weights = select(1.0 - frac, frac, corners > vec2(0.0));
            let weight = weights.x * weights.y;
            if weight > 0.0 {
                var texel = base + corners;
                var face = mapped.face;
                if any(texel < vec2(0.0)) || any(texel >= vec2(edge)) {
                    let uv = fma(texel + 0.5, vec2(2.0 / edge), vec2(-1.0));
                    let adjacent = face_uv(face_direction(face, uv));
                    face = adjacent.face;
                    texel = clamp(round(fma((adjacent.uv + 1.0) * 0.5,
                        vec2(edge), vec2(-0.5))), vec2(0.0), vec2(edge - 1.0));
                }
                total = fma(vec4(weight), textureLoad(source, vec2<i32>(texel), i32(face), 0), total);
            }
        }
    }
    return total;
}

fn cone(direction: vec3<f32>, roughness: f32, edge: f32) -> vec4<f32> {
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
    let taps = u32(clamp(floor(fma(roughness, 56.0, 8.0) + 0.5), 8.0, 64.0));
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
            total = fma(vec4(weight), sample_direction(ray, edge), total);
            weight_total += weight;
        }
    }
    return total / weight_total;
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>,
    @builtin(local_invocation_index) lane: u32) {
    if id.x < mip.edge && id.y < mip.edge {
        var value: vec4<f32>;
        if mip.level == 0u {
            value = textureLoad(source, vec2<i32>(id.xy), i32(id.z), 0);
        } else {
            let uv = fma(vec2<f32>(id.xy) + 0.5, vec2(2.0 / f32(mip.edge)), vec2(-1.0));
            value = cone(face_direction(id.z, uv), f32(mip.level) / f32(mip.levels - 1u),
                f32(textureDimensions(source).x));
        }
        pixels[mip.offset + (id.z * mip.edge + id.y) * mip.edge + id.x] =
            vec2(pack2x16float(value.rg), pack2x16float(value.ba));
    }
    // Account for each completed workgroup, including partial groups at small mips.
    workgroupBarrier();
    if lane == 0u && id.x < mip.edge && id.y < mip.edge {
        let texels = min(8u, mip.edge - id.x) * min(8u, mip.edge - id.y);
        atomicAdd(&coverage[0], texels);
        if mip.level != 0u {
            atomicAdd(&coverage[1], texels);
        }
    }
}
