fn trace_word(instance: u32, index: u32) -> vec4<u32> {
    if instance == 0u { return world_geometry[index]; }
    if instance == RAY_POSE { return posed_materials[index]; }
    return rigid_geometry[index];
}

// Direct visibility can stop at the first covered texel, matching the
// raster pass's blend threshold. Radiance queries need the nearest surface.
fn trace_mesh(ray: Ray, mesh: u32, instance: u32, blocker: bool) -> Hit {
    if !ray_valid(ray) { return bad_ray(); }
    let header = trace_word(instance, mesh);
    let parallel = abs(ray.direction) < vec3<f32>(1.0e-12);
    let inv = 1.0 / select(ray.direction, vec3<f32>(1.0), parallel);
    var best = ray_miss(ray.end);
    var index = 0u;
    while index < header.x {
        let address = mesh + 1u + 2u * index;
        let a = trace_word(instance, address);
        let b = trace_word(instance, address + 1u);
        let leaf = a.w != 0u;
        let overlap = ray_box(bitcast<vec3<f32>>(a.xyz), bitcast<vec3<f32>>(b.xyz), ray, inv, parallel, best.params.x);
        if !leaf && !overlap {
            if b.w <= index || b.w > header.x { return bad_ray(); }
            index = b.w;
            continue;
        }
        index++;
        if !leaf || !overlap { continue; }
        if b.w > header.z || a.w > header.z - b.w { return bad_ray(); }
        for (var i = 0u; i < a.w; i++) {
            let face = mesh + header.y + 4u * (b.w + i);
            let corner = trace_word(instance, face);
            let e0 = trace_word(instance, face + 1u);
            let e1 = trace_word(instance, face + 2u);
            let tvw = ray_triangle(ray, bitcast<vec3<f32>>(corner.xyz),
                bitcast<vec3<f32>>(e0.xyz), bitcast<vec3<f32>>(e1.xyz), best.params.x);
            if tvw.x < 0.0 || (tvw.x == best.params.x && e0.w >= best.key.w) { continue; }
            let transmission = ray_transmission(instance, mesh, corner.w, tvw.yz, 1.0);
            if blocker {
                if transmission <= 0.05 { return Hit(vec4<f32>(tvw, 0.0), vec4<u32>(face, mesh, instance, e0.w)); }
                continue;
            }
            if transmission >= 1.0 { continue; }
            best = Hit(vec4<f32>(tvw, transmission), vec4<u32>(face, mesh, instance, e0.w));
        }
    }
    return best;
}

// A refitted, stackless top-level tree. The children of a branch follow it
// in preorder. Mesh-local geometry is shared by every instance of a body.
struct RayBranch {
    low: vec3<f32>, escape: u32,
    high: vec3<f32>, mesh: u32,
    // Affine inverse rows stored as columns. A row vector times local
    // transforms a point. Its upper 3x3 directly transforms a normal.
    local: mat3x4<f32>,
    tint: vec4<f32>,
};

// Visibility links use a fixed interval and need no nearest-hit payload.
// Keep the static walk independent of mesh selection and candidate writes.
// Use exactly the same slab, barycentric and coverage predicates as trace_mesh.
fn world_blocked(ray: Ray) -> bool {
    if !ray_valid(ray) { return true; }
    let parallel = abs(ray.direction) < vec3<f32>(1.0e-12);
    let inv = 1.0 / select(ray.direction, vec3<f32>(1.0), parallel);
    let header = world_geometry[0u];
    var index = 0u;
    while index < header.x {
        let a = world_geometry[1u + index*2u];
        let b = world_geometry[2u + index*2u];
        let overlap = ray_box(bitcast<vec3<f32>>(a.xyz), bitcast<vec3<f32>>(b.xyz), ray, inv, parallel, ray.end);
        let next = select(b.w, index + 1u, overlap || a.w != 0u);
        if next <= index || next > header.x { return true; }
        index = next;
        if !overlap || a.w == 0u { continue; }
        if b.w > header.z || a.w > header.z - b.w { return true; }
        for (var i = 0u; i < a.w; i++) {
            let face = header.y + 4u*(b.w + i);
            let corner = world_geometry[face];
            let hit = ray_triangle(ray, bitcast<vec3<f32>>(corner.xyz),
                bitcast<vec3<f32>>(world_geometry[face + 1u].xyz),
                bitcast<vec3<f32>>(world_geometry[face + 2u].xyz), ray.end);
            if hit.x > 0.0 && ray_transmission(0u, 0u, corner.w, hit.yz, 1.0) <= 0.05 { return true; }
        }
    }
    return false;
}

fn closest_mobile(ray: Ray, counts: vec3<u32>, skip_root: u32, blocker: bool, fixed: Hit) -> Hit {
    var closest = fixed;
    if blocker && closest.key.x != RAY_MISS { return closest; }
    if closest.key.x == RAY_INVALID { return closest; }
    let parallel = abs(ray.direction) < vec3<f32>(1.0e-12);
    let inv = 1.0 / select(ray.direction, vec3<f32>(1.0), parallel);
    var index = 0u;
    while index < counts.x {
        let body = bodies[index];
        if !ray_box(body.low, body.high, ray, inv, parallel, closest.params.x) {
            if body.escape <= index || body.escape > counts.x { return bad_ray(); }
            index = body.escape;
            continue;
        }
        index++;
        if body.mesh == RAY_INVALID { continue; }
        let point = vec4<f32>(ray.origin,1.0) * body.local;
        let direction = vec4<f32>(ray.direction,0.0) * body.local;
        let result = trace_mesh(Ray(point,ray.start,direction,closest.params.x), body.mesh, index, blocker);
        if blocker && result.key.x != RAY_MISS { return result; }
        if result.key.x == RAY_INVALID { return result; }
        if result.key.x != RAY_MISS { closest = result; }
    }
    return trace_poses(ray, counts, 0u, skip_root, blocker, closest);
}

// Blend transmission is evaluated in distance order; multiplying hits
// encountered during traversal would also attenuate panes behind the surface.
fn trace_with_first(ray: Ray, counts: vec3<u32>, fixed: Hit, opaque_ends_path: bool) -> Hit {
    var segment = ray;
    var transmission = 1.0;
    for (var layer = 0u; layer < 16u; layer++) {
        var static_hit=fixed;
        if layer>0u {static_hit=trace_mesh(segment,0u,0u,false);}
        // Only a transmission query can ignore the identity of the nearest
        // surface. When all mobile coverage is binary, an intervening hit
        // can only leave this first static blocker in place or replace it
        // with another fully opaque blocker. Never skip a partial layer.
        if opaque_ends_path && static_hit.params.w==0.0 {return static_hit;}
        // Beyond the final static layer, any opaque mobile blocker ends
        // the transmission query. Keep full ordering through every pane.
        let any_blocker = opaque_ends_path && static_hit.key.x==RAY_MISS;
        var hit = closest_mobile(segment,counts,0u,any_blocker,static_hit);
        if hit.key.x == RAY_INVALID { return hit; }
        if hit.key.x == RAY_MISS || hit.params.w <= 0.0 {
            hit.params.w = transmission;
            return hit;
        }
        transmission *= hit.params.w;
        segment.start = hit.params.x + 0.00001;
        if segment.start >= segment.end || transmission < 0.0001 {
            var escape = ray_miss(ray.end);
            escape.params.w = transmission;
            return escape;
        }
    }
    return bad_ray();
}

struct Receiver {
    normal: vec3<f32>,
    geometric: vec3<f32>,
    albedo: vec3<f32>,
    emission: vec3<f32>,
    controller: u32,
};

fn incident_surface(hit: Hit) -> Receiver {
    let row = hit.key.x;
    let id = hit.key.z;
    var surface: Receiver;
    surface.controller = RAY_INVALID;
    if id == RAY_POSE {
        let triangle = posed_faces[row];
        surface.geometric = normalize(cross(triangle.edge0.xyz,triangle.edge1.xyz));
        surface.normal = surface.geometric;
        surface.albedo = unpack4x8unorm(bitcast<u32>(triangle.edge0.w)).rgb;
        return surface;
    }
    let edge0 = bitcast<vec3<f32>>(trace_word(id,row + 1u).xyz);
    let edge1 = bitcast<vec3<f32>>(trace_word(id,row + 2u).xyz);
    let data = trace_word(id,row + 3u);
    let weights = vec3<f32>(1.0 - hit.params.y - hit.params.z, hit.params.yz);
    let shading = (unpack4x8unorm(data.x).xyz * weights.x + unpack4x8unorm(data.y).xyz * weights.y
        + unpack4x8unorm(data.z).xyz * weights.z) * 2.0 - 1.0;
    surface.geometric = cross(edge0, edge1);
    surface.normal = shading;
    surface.albedo = unpack4x8unorm(data.w).rgb;
    if id > 0u {
        let inverse = bodies[id-1u].local;
        surface.albedo *= bodies[id-1u].tint.rgb;
        let normal_matrix = mat3x3<f32>(inverse[0].xyz, inverse[1].xyz, inverse[2].xyz);
        surface.geometric = normal_matrix * surface.geometric;
        surface.normal = normal_matrix * surface.normal;
    }
    surface.geometric = normalize(surface.geometric);
    if dot(surface.normal,surface.normal) < 1.0e-10 { surface.normal = surface.geometric; }
    surface.normal = normalize(surface.normal);
    let tag = trace_word(id,row).w;
    if tag > 1u {
        let record = hit.key.y + tag;
        if (trace_word(id,record).w & 8u) != 0u {
            let lamp = trace_word(id, record+4u);
            surface.emission = bitcast<vec3<f32>>(lamp.xyz);
            surface.controller = lamp.w;
        }
    }
    return surface;
}
