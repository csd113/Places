// Parameters remain in world distances even when rays are transformed into
// the mesh's local frame. Keep the transformed direction unnormalized.
const RAY_POSE: u32 = 0xfffffffdu;
const RAY_INVALID: u32 = 0xffffffffu;
const RAY_MISS: u32 = 0xfffffffeu;

struct Ray {
    origin: vec3<f32>,
    start: f32,
    direction: vec3<f32>,
    end: f32,
};

struct Hit {
    // World ray parameter, barycentric coordinates of vertices B and C,
    // and the transmission remaining if this is a blended surface.
    params: vec4<f32>,
    // Triangle row, mesh base, instance id (0 = world), surface id.
    key: vec4<u32>,
};

fn ray_miss(limit: f32) -> Hit {
    return Hit(vec4<f32>(limit, 0.0, 0.0, 1.0), vec4<u32>(RAY_MISS));
}
fn bad_ray() -> Hit {
    return Hit(vec4<f32>(0.0), vec4<u32>(RAY_INVALID));
}
fn ray_valid(ray: Ray) -> bool {
    // Ordered comparisons also reject NaNs. Bounds keep products finite.
    return all(abs(ray.origin) < vec3<f32>(1.0e12)) && all(abs(ray.direction) < vec3<f32>(1.0e12))
        && dot(ray.direction, ray.direction) > 1.0e-24
        && ray.start >= 0.0 && ray.end > ray.start && ray.end < 1.0e12;
}

fn ray_box(low: vec3<f32>, high: vec3<f32>, ray: Ray, inv: vec3<f32>,
           parallel: vec3<bool>, limit: f32) -> bool {
    if any(parallel & ((ray.origin < low) | (ray.origin > high))) { return false; }
    let a = (low - ray.origin) * inv;
    let b = (high - ray.origin) * inv;
    let near = select(min(a,b), vec3<f32>(ray.start), parallel);
    let far = select(max(a,b), vec3<f32>(limit), parallel);
    let first = max(max(near.x, near.y), max(ray.start, near.z));
    let last = min(min(far.x, far.y), min(limit, far.z));
    return first <= last + 1.0e-6 * max(1.0, abs(last));
}

// Coordinates are never reconstructed by subtracting a large world hit point.
// The determinant test is relative to both edge length and ray magnitude.
fn ray_triangle(ray: Ray, a: vec3<f32>, e0: vec3<f32>, e1: vec3<f32>, limit: f32) -> vec3<f32> {
    let cross_ray = cross(ray.direction, e1);
    let det = dot(e0, cross_ray);
    let miss = vec3<f32>(-1.0);
    if det * det <= 1.0e-16 * dot(e0,e0) * dot(cross_ray,cross_ray) { return miss; }
    let diff = ray.origin - a;
    let q = cross(diff, e0);
    let tvw = vec3<f32>(dot(e1, q), dot(diff, cross_ray), dot(ray.direction, q)) / det;
    if !(tvw.x > ray.start && tvw.x <= limit && min(tvw.y, tvw.z) >= -1.0e-6 && tvw.y + tvw.z <= 1.000001) {
        return miss;
    }
    return tvw;
}

fn alpha_texel(instance: u32, mesh: u32, image: vec4<u32>, texel: vec2<i32>) -> f32 {
    let extent = vec2<i32>(image.yz);
    var address = clamp(texel, vec2<i32>(0), extent - 1);
    if (image.w & 4u) != 0u {
        // The input is already reduced to the one-texel bilinear guard.
        address = select(texel, texel + extent, texel < vec2<i32>(0));
        address = select(address, address - extent, address >= extent);
    }
    let pixel = u32(address.y) * image.y + u32(address.x);
    let row = trace_word(instance, mesh + image.x + pixel / 16u);
    return unpack4x8unorm(row[(pixel >> 2u) & 3u])[pixel & 3u];
}

// Opaque returns zero transmission, holes return one. The same texel centres,
// address modes and numeric level-zero alpha as CPU ray coverage are used.
fn ray_transmission(instance: u32, mesh: u32, tag: u32, bary: vec2<f32>, opacity: f32) -> f32 {
    if tag == 0u { return select(1.0, 0.0, opacity >= 0.5); }
    if tag == 1u { return 1.0; }
    let slot = mesh + tag;
    let image = trace_word(instance, slot);
    let mode = image.w & 3u;
    if mode == 0u { return 0.0; }
    let parameters = bitcast<vec4<f32>>(trace_word(instance, slot + 2u));
    let vertices = bitcast<vec4<f32>>(trace_word(instance, slot + 3u)).xyz;
    let weights = vec3<f32>(1.0 - bary.x - bary.y, bary);
    var coverage = dot(weights, vertices) * parameters.z * opacity;
    if image.y > 0u && image.z > 0u {
        let ab = bitcast<vec4<f32>>(trace_word(instance, slot + 1u));
        let uv = ab.xy * weights.x + ab.zw * weights.y + parameters.xy * weights.z;
        let unit = select(saturate(uv), fract(uv), (image.w & 4u) != 0u);
        let point = unit * vec2<f32>(image.yz) - 0.5;
        let lower = vec2<i32>(floor(point));
        let f = fract(point);
        let a = alpha_texel(instance, mesh, image, lower);
        let b = alpha_texel(instance, mesh, image, lower + vec2<i32>(1,0));
        let c = alpha_texel(instance, mesh, image, lower + vec2<i32>(0,1));
        let d = alpha_texel(instance, mesh, image, lower + vec2<i32>(1,1));
        coverage *= mix(mix(a,b,f.x), mix(c,d,f.x), f.y);
    }
    if mode == 1u { return select(1.0, 0.0, coverage >= parameters.w); }
    return 1.0 - saturate(coverage);
}
