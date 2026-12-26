// Test the bounded forest or just one receiver's subtree. Every branch
// advances or escapes forward. Self occlusion, direct light and probe rays
// use the same material coverage and barycentric coordinates.
fn trace_poses(ray: Ray, counts: vec3<u32>, first: u32, skip_root: u32, blocker: bool, prior: Hit) -> Hit {
    let parallel = abs(ray.direction) < vec3<f32>(1.0e-12);
    let inv = 1.0 / select(ray.direction, vec3<f32>(1.0), parallel);
    var closest = prior;
    var index = first;
    // Consecutive posed roots form a forest. A root's escape is the next
    // character. Empty or retired buffer suffixes are never considered.
    while index < counts.y {
        let node = actors[index];
        if index + 1u == skip_root || !ray_box(node.minimum, node.maximum, ray, inv, parallel, closest.params.x) {
            if node.escape <= index || node.escape > counts.y { return bad_ray(); }
            index = node.escape;
            continue;
        }
        index++;
        if node.count == 0u { continue; }
        if node.first > counts.z || node.count > counts.z - node.first { return bad_ray(); }
        for (var slot = node.first; slot < node.first + node.count; slot++) {
            let face = posed_faces[slot];
            if face.a_solid.w <= 0.0 { continue; }
            let tvw = ray_triangle(ray, face.a_solid.xyz, face.edge0.xyz, face.edge1.xyz, closest.params.x);
            if tvw.x > 0.0 {
                let tag = bitcast<u32>(face.edge1.w) & 0x3fffffffu;
                let through = ray_transmission(RAY_POSE, 0u, tag, tvw.yz, face.a_solid.w);
                if blocker {
                    if through <= 0.05 { return Hit(vec4<f32>(tvw,0.0), vec4<u32>(slot,0u,RAY_POSE,slot)); }
                    continue;
                }
                if through < 1.0 {
                    closest = Hit(vec4<f32>(tvw,through), vec4<u32>(slot,0u,RAY_POSE,slot));
                }
            }
        }
    }
    return closest;
}

fn posed_character_visible(point: vec3<f32>, normal: vec3<f32>, source: vec3<f32>, root_value: f32, scale: f32) -> bool {
    if root_value == 0.0 { return true; }
    if root_value < 0.0 { return false; }
    let root = u32(root_value - 1.0);
    if root >= arrayLength(&actors) { return false; }
    let end = actors[root].escape;
    if end <= root || end > arrayLength(&actors) { return false; }
    let origin = point + normal * (0.0002 * scale);
    let segment = source-origin;
    let distance = length(segment);
    let start = 0.00005*scale;
    let limit = distance-0.00001*scale;
    if limit <= start { return true; }
    let ray = Ray(origin,start,segment/distance,limit);
    let counts = vec3<u32>(0u,end,arrayLength(&posed_faces));
    return trace_poses(ray,counts,root,0u,true,ray_miss(limit)).key.x == RAY_MISS;
}
