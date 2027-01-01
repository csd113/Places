// Full-resolution, same-frame screen detail. All rays read the immutable
// opaque view before specular composition, antialiasing and refraction.
struct View {
    clip_from_world: mat4x4<f32>,
    world_from_clip: mat4x4<f32>,
    eye_scale: vec4<f32>,
    anchors: array<vec4<f32>, 2>,
    // Access taps, specular steps, diagnostic, distance in metres.
    budget: vec4<u32>,
    reflection_fade: vec4<f32>,
};

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var opaque: texture_2d<f32>;
@group(0) @binding(2) var depths: texture_depth_2d;
@group(0) @binding(3) var receivers: texture_2d<u32>;
@group(1) @binding(1) var probe_other: texture_cube<f32>;
@group(1) @binding(4) var probe_map: texture_cube<f32>;
@group(1) @binding(6) var reflection_sampler: sampler;

@vertex
fn fullscreen(@builtin(vertex_index) n: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(vec2<f32>(f32(n & 1u), f32(n >> 1u)) * 4.0 - 1.0, 0.0, 1.0);
}

fn reconstruct(pixel: vec2<f32>, depth: f32, dimensions: vec2<f32>) -> vec3<f32> {
    let ndc = pixel / dimensions * vec2(2.0,-2.0) + vec2(-1.0,1.0);
    let v = view.world_from_clip * vec4(ndc, depth, 1.0);
    return v.xyz / max(v.w, 1.0e-7);
}

fn receiver_normal(packed: u32) -> vec3<f32> {
    let xy = unpack2x16unorm(packed) * 2.0 - 1.0;
    let z = 1.0 - abs(xy.x) - abs(xy.y);
    let signs = select(vec2(-1.0), vec2(1.0), xy >= vec2(0.0));
    return normalize(vec3(xy + signs * min(z, 0.0), z));
}

fn on_screen(p: vec2<f32>, size: vec2<f32>) -> bool {
    return all(p >= vec2(0.0)) && all(p < size);
}

// Paired spiral in receiver space. Fixed pixel centres avoid frame noise.
// Weight by actual metric distance to reject unrelated foreground silhouettes.
fn accessibility(pixel: vec2<f32>, size: vec2<f32>, point: vec3<f32>, n: vec3<f32>, w: f32) -> f32 {
    let taps = view.budget.x;
    if taps == 0u { return 1.0; }
    let radius = min(86.0, view.eye_scale.w * 0.32 / w);
    if radius < 1.0 { return 1.0; }
    var direction = vec2(0.893, 0.450);
    var sum = 0.0;
    for (var k = 0u; k < taps; k++) {
        let t = (f32(k) + 0.75) / f32(taps);
        let step = (1.0 + radius * t * t) * direction;
        direction = vec2(-0.737369 * direction.x - 0.675490 * direction.y,
                          0.675490 * direction.x - 0.737369 * direction.y);
        let p = floor(pixel + step) + 0.5;
        if !on_screen(p, size) { continue; }
        let depth = textureLoad(depths, vec2<i32>(p), 0);
        if depth >= 1.0 { continue; }
        let delta = reconstruct(p, depth, size) - point;
        let dist2 = dot(delta, delta);
        let elevation = (dot(n, delta) - 0.0025) * inverseSqrt(max(0.000001, dist2));
        sum += saturate(elevation - 0.085) * saturate(1.0 - dist2 / (0.32 * 0.32));
    }
    return 1.0 - min(0.76, sum * (1.85 / f32(taps)));
}

fn projected(ray: vec4<f32>) -> vec2<f32> {
    return ray.xy / ray.w * vec2(0.5, -0.5) + 0.5;
}

fn gap(ray: vec4<f32>, pixel: vec2<i32>) -> f32 {
    // Perspective clip W is forward distance. The inverse projection has
    // the same last row after multiplication by a rigid view inverse.
    let z = textureLoad(depths, pixel, 0);
    let iw = view.world_from_clip[2].w * z + view.world_from_clip[3].w;
    return ray.w - 1.0 / max(iw, 0.000001);
}

fn screen_hit(point: vec3<f32>, n: vec3<f32>, reflected: vec3<f32>,
              roughness: f32, size: vec2<f32>, response: vec3<f32>) -> vec4<f32> {
    let steps = view.budget.y;
    if steps == 0u || roughness >= 0.74 { return vec4(0.0); }
    // Bound the screen hit's eventual share before marching. Rough, weak
    // finishes retain the same filtered local reflection throughout the fade.
    var gloss = 1.0 - smoothstep(0.3, 0.74, roughness);
    if view.reflection_fade.x>0.0 {
        let strength = max(response.r,max(response.g,response.b))*gloss;
        gloss *= smoothstep(view.reflection_fade.x,view.reflection_fade.y,strength);
        if gloss<=0.0 {return vec4(0.0);}
    }
    let start = view.clip_from_world * vec4(point + n * 0.018, 1.0);
    let delta = view.clip_from_world * vec4(reflected * f32(view.budget.w), 0.0);
    var last = 0.0;
    for (var k = 1u; k <= steps; k++) {
        let u = f32(k) / f32(steps);
        let t = u * u;
        let ray = start + t * delta;
        if ray.w <= 0.05 || ray.z <= 0.0 || ray.z >= ray.w { break; }
        let pixel = projected(ray) * size;
        if !on_screen(pixel, size) { break; }
        var thickness = gap(ray, vec2<i32>(pixel));
        if thickness < 0.0 {
            last = t;
            continue;
        }
        // First crossing. Wide depth discontinuities and backfaces are
        // missing information: keep the local cube instead of a streak.
        var lo = last;
        var hi = t;
        // Keep the last bracket within the thickness tolerance even
        // when a long ray takes wider steps at the far end.
        let splits = select(4,5,(hi-lo)*abs(delta.w)>16.0*0.085);
        for (var i = 0; i < splits; i++) {
            let mid = 0.5 * (lo + hi);
            let probe = start + mid * delta;
            let separation = gap(probe, vec2<i32>(projected(probe) * size));
            if separation < 0.0 { lo = mid; }
            else {
                hi = mid;
                thickness = separation;
            }
        }
        let hit = start + hi * delta;
        let uv = projected(hit);
        let at = vec2<i32>(uv * size);
        if thickness > 0.085 || hi * f32(view.budget.w) < 0.035 { break; }
        let facing = dot(-reflected, receiver_normal(textureLoad(receivers, at, 0).x));
        let edge = min(uv, 1.0 - uv);
        let confidence = smoothstep(0.0, 0.085, min(edge.x, edge.y))
            * (1.0 - smoothstep(0.67, 1.0, hi)) * smoothstep(0.02, 0.25, facing)
            * gloss * (1.0 - smoothstep(0.04, 0.085, thickness));
        if confidence<=0.0 {break;}
        let blur = min(6.0, roughness * roughness * view.eye_scale.w * hi * f32(view.budget.w) / hit.w);
        let d = vec2(blur) / size;
        var color = textureSampleLevel(opaque, reflection_sampler, uv, 0.0).rgb;
        if blur > 0.5 {
            color = (2.0 * color
                + textureSampleLevel(opaque, reflection_sampler, uv + d, 0.0).rgb
                + textureSampleLevel(opaque, reflection_sampler, uv - d, 0.0).rgb
                + textureSampleLevel(opaque, reflection_sampler, uv + d * vec2(1.0,-1.0), 0.0).rgb
                + textureSampleLevel(opaque, reflection_sampler, uv + d * vec2(-1.0,1.0), 0.0).rgb) / 6.0;
        }
        return vec4(color, confidence);
    }
    return vec4(0.0);
}

@fragment
fn compose(@builtin(position) coord: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(coord.xy);
    let raw = textureLoad(opaque, pixel, 0);
    let depth = textureLoad(depths, pixel, 0);
    let mode = view.budget.z;
    if depth >= 1.0 || (mode > 0u && mode < 8u) { return vec4(raw.rgb, 1.0); }
    let material = textureLoad(receivers, pixel, 0).xy;
    let n = receiver_normal(material.x);
    let terms = unpack4x8unorm(material.y);
    let size = vec2<f32>(textureDimensions(depths));
    let point = reconstruct(coord.xy, depth, size);
    let w = 1.0 / max(0.000001, view.world_from_clip[2].w * depth + view.world_from_clip[3].w);
    var access = 1.0;
    if raw.a > 0.005 || mode == 8u { access = accessibility(coord.xy, size, point, n, w); }
    if mode == 8u { return vec4(vec3(access), 1.0); }
    var specular = vec3(0.0);
    var confidence = 0.0;
    if any(terms.rgb > vec3(0.0)) {
        let reflected = reflect(normalize(point - view.eye_scale.xyz), n);
        let cube = local_radiance(point, reflected, terms.w, view.anchors[0], view.anchors[1]);
        let hit = screen_hit(point, n, reflected, terms.w, size, terms.rgb * terms.rgb);
        confidence = hit.a;
        specular = terms.rgb * terms.rgb * mix(cube, hit.rgb, confidence);
    }
    if mode == 9u { return vec4(vec3(confidence), 1.0); }
    if mode == 10u { return vec4(specular, 1.0); }
    return vec4(raw.rgb * mix(1.0, access, saturate(raw.a)) + specular, 1.0);
}

// One instanced batch in the existing opaque resolve. Project onto the
// supporting floor, then require that very surface in the current depth.
struct Footprint {
    @builtin(position) clip: vec4<f32>,
    @location(0) centre: vec3<f32>,
    @location(1) shape: vec2<f32>,
};

@vertex
fn footprint(@builtin(vertex_index) i: u32, @location(0) centre: vec3<f32>,
             @location(2) span: vec4<f32>) -> Footprint {
    let corners = array<vec2<f32>,6>(vec2(-1.,-1.),vec2(1.,-1.),vec2(-1.,1.),
                                     vec2(-1.,1.),vec2(1.,-1.),vec2(1.,1.));
    let step = corners[i]*span.z;
    let p = centre+vec3<f32>(step.x,0.0,step.y);
    return Footprint(view.clip_from_world*vec4(p,1.0),centre,span.zw);
}

@fragment
fn contact_shadow(in: Footprint) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy);
    let depth = textureLoad(depths,pixel,0);
    let n = receiver_normal(textureLoad(receivers,pixel,0).x);
    let p = reconstruct(in.clip.xy,depth,vec2<f32>(textureDimensions(depths)));
    let d = p-in.centre;
    if depth>=1.0 || n.y<0.72 || abs(d.y)>0.024 {discard;}
    let r2 = dot(d.xz,d.xz)/max(0.00001,in.shape.x*in.shape.x);
    let coverage = saturate(1.0-r2);
    return vec4(0.0,0.0,0.0,in.shape.y*coverage*coverage);
}
