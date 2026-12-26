fn cabin_local(light: LiveLight, position: vec3<f32>) -> vec3<f32> {
    let relative = position - light.axis_u.xyz;
    let right = light.axis_v.xy;
    return vec3<f32>(dot(relative.xz, right), relative.y,
                     dot(relative.xz, vec2<f32>(-right.y, right.x)));
}

fn cabin_section_visible(source: vec3<f32>, point: vec3<f32>, section: vec4<f32>, floor_y: f32) -> bool {
    if (point.z >= section.x - 0.0001) { return true; }
    let ray = point - source;
    // Clip to the receiver when it lies inside the stock's depth, so an
    // oblique ray cannot enter the side of a leaf/pocket between its faces.
    let planes = vec2<f32>(section.x, max(point.z, section.y));
    for (var face = 0u; face < 2u; face = face + 1u) {
        let crossing = source + ray * ((planes[face] - source.z) / ray.z);
        // Keep boundary rays on the opaque side under rotated f32 transforms.
        if (abs(crossing.x) >= section.z - 0.0001 || crossing.y < floor_y || crossing.y > section.w) {
            return false;
        }
    }
    return true;
}

// Trace the finite source/receiver segment through the opaque convex cabin and
// both faces of both sliding door pairs. The aperture follows exactly the same
// eased pose and centre seal as render/collision; a closed gap admits no ray.
// This runs in the shared world/decal/reflection shader, in every quality mode.
fn cabin_light_visible(light: LiveLight, profile: Cabin, world_position: vec3<f32>) -> bool {
    let doors = select(profile.doors.xyxy, profile.doors, light.axis_v.z > 0.5);
    let point = cabin_local(light, world_position);
    let bounds = profile.bounds;
    if (point.z >= bounds.w - 0.0001) {
        return abs(point.x) <= bounds.x + 0.0001 && point.y >= -0.0001 &&
               point.y <= bounds.y + 0.0001 && point.z <= bounds.z + 0.0001;
    }
    let panel_back = max(doors.x, doors.z);
    if (light.axis_u.w <= 0.0 && point.z < panel_back - 0.0001) {
        return false;
    }
    let source = cabin_local(light, light.position_range.xyz);
    let ray = point - source;
    let aperture = profile.portal;
    // Opaque sill stock spans both tracks and extends into the hall. Reject
    // rays that enter its top before reaching a lower receiver.
    if (point.y < aperture.y - 0.0001) {
        let sill = source + ray * ((aperture.y - source.y) / ray.y);
        if (abs(sill.x) <= 0.86 && sill.z >= -0.32 && sill.z <= 0.42) {
            return false;
        }
    }
    let hall_front = 0.0;
    if (point.z < hall_front) {
        // Beyond the hall mouth, a centred source's complete aperture stack
        // reduces to one angular interval. The hall mouth bounds the fixed
        // stock, the furthest door face bounds the moving gap, the nearest
        // header bounds the top, and the hall mouth bounds the bottom. Keep
        // the full finite sections below for receivers within the tracks.
        let depth = source.z - point.z;
        let door_front = min(doors.y, doors.w);
        let centre_margin = abs(source.x) + 0.0001;
        let horizontal = min((aperture.w - centre_margin) / (source.z - hall_front),
                             (light.axis_u.w - centre_margin) / (source.z - door_front));
        let down = -ray.y / depth;
        let minimum_down = (source.y - aperture.z) / (source.z - bounds.w);
        let maximum_down = (source.y - aperture.y) / (source.z - hall_front);
        return abs(ray.x) < horizontal * depth && down >= minimum_down && down <= maximum_down;
    }
    // Manufactured jamb, pocket liners and hall mouth from the rigid GLB
    // contract: back/front Z, clear half-width, clear height. Trace complete
    // depth intervals, including receivers within the recessed channels.
    let sections = array<vec4<f32>, 4>(
        vec4<f32>(bounds.w, 0.312, aperture.x, aperture.z),
        vec4<f32>(0.260, 0.235, 0.679, aperture.z),
        vec4<f32>(0.225, 0.195, 0.675, aperture.z),
        vec4<f32>(0.138, 0.0, aperture.w, aperture.z));
    for (var section = 0u; section < 4u; section = section + 1u) {
        if (!cabin_section_visible(source, point, sections[section], aperture.y)) {
            return false;
        }
    }
    for (var track = 0u; track < 2u; track = track + 1u) {
        // Trace the main rendered skin, not the wider conservative collider or
        // the concealed centre seal. The clear half-gap includes that seal.
        let back = doors[track * 2u];
        let front = doors[track * 2u + 1u];
        let section = vec4<f32>(back, front, light.axis_u.w, aperture.z);
        if (!cabin_section_visible(source, point, section, aperture.y)) {
            return false;
        }
    }
    return true;
}
