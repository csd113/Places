// Robust transport for nonresident, pending and out-of-range depth faces.
// Ray parameter here is in metres. A zero length segment has no blocker.
fn segment_visibility(a: vec3<f32>, b: vec3<f32>, counts: vec3<u32>, skip_root: u32) -> f32 {
    let direction = b - a;
    let reach = length(direction);
    if reach < 0.0002 { return 1.0; }
    let ray = Ray(a, 0.0001, direction / reach, reach - 0.00005);
    if world_blocked(ray) { return 0.0; }
    let hit = closest_mobile(ray, counts, skip_root, true, ray_miss(ray.end));
    return select(0.0, 1.0, hit.key.x == RAY_MISS);
}
