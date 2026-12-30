//! Admission and the editor use the same fully prepared player footprint.
use crate::engine::{
    collision::{
        CONTACT_EPS, PLAYER_HEIGHT, PLAYER_RADIUS, square_overlaps_door, square_overlaps_wall,
    },
    entities::EntityWorld,
    level::{FloorRect, LevelDef, LevelSurfaces, SpawnDef},
    package::collision::CompiledCollision,
};
use glam::{Vec2, Vec3};

/// Missing teams are allowed while placing starts. Verify every occupied
/// slot without changing a pose, dropping an object or moving another player.
pub fn validate_starts(level: &LevelDef) -> Result<(), String> {
    super::validate_authoring(level)?;
    let Some(teams) = &level.prop_hunt else {
        return Ok(());
    };
    if teams.hunters.is_empty() && teams.props.is_empty() {
        return Ok(());
    }
    let mut geometry = CompiledCollision::from_level(level);
    let surfaces = LevelSurfaces::new(level);
    geometry.walls.extend(
        level
            .props
            .iter()
            .filter(|prop| prop.is_physics_movable() || !prop.solid)
            .filter_map(|prop| prop.placement_collider(&surfaces)),
    );
    let actors = EntityWorld::from_level(level);
    let mut occupied: Vec<(Vec3, &str, usize)> = Vec::with_capacity(4);
    for (role, number, pose) in teams.starts() {
        let feet = standing_position(&geometry, &actors, pose)
            .map_err(|reason| format!("Prop Hunt {role} start {number} {reason}"))?;
        for (other, team, index) in &occupied {
            let span = Vec3::new(
                (other.x - feet.x).abs(),
                (other.y - feet.y).abs(),
                (other.z - feet.z).abs(),
            );
            if span.y < PLAYER_HEIGHT - CONTACT_EPS
                && span.x.max(span.z) < PLAYER_RADIUS.mul_add(2.0, -CONTACT_EPS)
            {
                return Err(format!(
                    "Prop Hunt {role} start {number} overlaps {team} start {index}. Move one start at least 0.8 m away"
                ));
            }
        }
        occupied.push((feet, role, number));
    }
    Ok(())
}

fn standing_position(
    geometry: &CompiledCollision,
    actors: &EntityWorld,
    pose: &SpawnDef,
) -> Result<Vec3, &'static str> {
    let point = Vec2::new(pose.x, pose.z);
    let half = PLAYER_RADIUS - CONTACT_EPS;
    let y = geometry
        .floor
        .placement_height_at(pose.x, pose.z)
        .ok_or("needs a walkable floor")?;
    let feet = Vec3::new(pose.x, y, pose.z);
    if !geometry
        .floor
        .fully_supports(FloorRect::around(point, half), y)
        || geometry
            .floor
            .hull_support(point, half, y + PLAYER_HEIGHT - CONTACT_EPS)
            .is_some_and(|(top, _)| top > y + CONTACT_EPS)
    {
        return Err(
            "needs level support under the entire player. Move away from steps, slopes and open edges",
        );
    }
    if geometry
        .water
        .sample(pose.x, pose.z, y)
        .is_some_and(|sample| sample.swimming && sample.surface_y > y + CONTACT_EPS)
    {
        return Err("is under water. Place starts on dry land");
    }
    let mut ceiling = false;
    geometry
        .ceiling
        .for_each_hull_contact(point, half, y, PLAYER_HEIGHT, |_| ceiling = true);
    if ceiling
        || geometry
            .ceiling
            .ceiling_above_hull(pose.x, pose.z, half, y)
            .is_some_and(|roof| roof < y + PLAYER_HEIGHT - CONTACT_EPS)
    {
        return Err("needs at least 1.8 m of headroom");
    }
    if geometry
        .walls
        .iter()
        .chain(actors.player_barriers())
        .any(|wall| {
            wall.max_y > y + CONTACT_EPS
                && wall.min_y < y + PLAYER_HEIGHT - CONTACT_EPS
                && square_overlaps_wall(point, half, wall)
        })
    {
        return Err("overlaps a wall or object. Allow 0.4 m on each side");
    }
    if actors.door_colliders().iter().any(|door| {
        door.overlaps_body_y(y, PLAYER_HEIGHT) && square_overlaps_door(point, half, door)
    }) {
        return Err("intersects a door, mechanism or actor");
    }
    Ok(feet)
}
