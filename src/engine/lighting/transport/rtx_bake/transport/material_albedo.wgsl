// Raw source RGBA8, never sampled with the renderer's texture filtering.
struct AlbedoRow {
    tint: vec4<f32>,
    first: vec4<f32>,
    second: vec4<f32>,
    third: vec4<f32>,
    uv_y: vec4<f32>,
    destination: vec4<u32>,
}

@group(0) @binding(0) var<storage, read> pixels: array<u32>;
@group(0) @binding(1) var<storage, read> rows: array<AlbedoRow>;
@group(0) @binding(2) var<storage, read_write> result: array<vec4<f32>>;
@group(0) @binding(3) var<uniform> image_range: vec4<u32>;
@group(0) @binding(4) var<storage, read_write> counters: array<atomic<u32>>;

fn decode_color(byte: u32) -> f32 {
    let srgb = f32(byte) / 255.0;
    if srgb <= 0.04045 {
        return srgb / 12.92;
    }
    return pow((srgb + 0.055) / 1.055, 2.4);
}

fn pixel_rgb(word: u32) -> vec3<f32> {
    return vec3(decode_color(word & 255u), decode_color((word >> 8u) & 255u),
        decode_color((word >> 16u) & 255u));
}

fn mean_rgb(texels: u32) -> vec3<f32> {
    // Retain the CPU traversal and rounding order. Positive alpha is an
    // inclusion test, so even alpha 1 has the same weight as alpha 255.
    let stride = max(1u, texels / 1024u);
    var sum = vec3(0.0);
    var accepted = 0u;
    for (var index = 0u; index < texels; index += stride) {
        let pixel = pixels[index];
        if pixel >> 24u != 0u {
            sum += pixel_rgb(pixel);
            accepted += 1u;
        }
    }
    atomicAdd(&counters[3], accepted);
    if accepted == 0u {
        return vec3(1.0);
    }
    return sum / f32(accepted);
}

fn texture_coordinate(uv: vec2<f32>, extent: vec2<u32>) -> vec2<u32> {
    let finite = (bitcast<vec2<u32>>(uv) & vec2(0x7f800000u)) != vec2(0x7f800000u);
    let unit = clamp(select(vec2(0.0), uv, finite), vec2(0.0), vec2(1.0));
    return min(vec2<u32>(floor(unit * vec2<f32>(extent))), extent - vec2(1u));
}

fn prop_rgb(row: AlbedoRow, extent: vec2<u32>) -> vec3<f32> {
    let base = row.tint.xyz * ((row.first.xyz + row.second.xyz + row.third.xyz) / 3.0);
    if extent.x == 0u || extent.y == 0u {
        return base;
    }
    let first = vec2(row.first.w, row.uv_y.x);
    let second = vec2(row.second.w, row.uv_y.y);
    let third = vec2(row.third.w, row.uv_y.z);
    let texel = texture_coordinate((first + second + third) / 3.0, extent);
    atomicAdd(&counters[4], 1u);
    // Alpha is consumed separately by ray coverage, including a zero-alpha sample.
    return base * pixel_rgb(pixels[texel.y * extent.x + texel.x]);
}

@compute @workgroup_size(64)
fn material_albedo(@builtin(global_invocation_id) id: vec3<u32>,
    @builtin(local_invocation_index) lane: u32) {
    let count = image_range.w;
    if id.x >= count {
        return;
    }
    let source = image_range.z + id.x;
    let extent = image_range.xy;
    let texels = extent.x * extent.y;
    if source >= arrayLength(&rows) || id.x >= arrayLength(&result)
        || any(extent > vec2(1024u)) || texels > arrayLength(&pixels) {
        atomicAdd(&counters[5], 1u);
        return;
    }
    let row = rows[source];
    var albedo = vec3(0.0);
    if row.destination.x == 0u {
        albedo = row.tint.xyz * mean_rgb(texels);
        atomicAdd(&counters[1], 1u);
    } else if row.destination.x == 1u {
        albedo = prop_rgb(row, extent);
        atomicAdd(&counters[2], 1u);
    } else {
        atomicAdd(&counters[5], 1u);
        return;
    }
    if any((bitcast<vec3<u32>>(albedo) & vec3(0x7fffffffu)) > vec3(0x7f800000u)) {
        atomicAdd(&counters[5], 1u);
        return;
    }
    result[id.x] = vec4(clamp(albedo, vec3(0.0), vec3(1.0)), bitcast<f32>(row.destination.y));
    if lane == 0u {
        atomicAdd(&counters[0], min(64u, count - id.x));
    }
}
