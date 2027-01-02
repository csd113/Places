//! Member transfers are checked on the private destination before installation.
pub(super) mod cargo;
pub(super) mod elevator;

use super::Game;
use crate::engine::level::LevelDef;

pub(super) fn apply_linked_arrival(
    candidate: &mut Game,
    level: &LevelDef,
    arrival: &crate::engine::entities::logic::LinkedArrival,
) -> Result<(), String> {
    let point = level
        .arrivals
        .iter()
        .find(|point| level.id == arrival.level && point.id == arrival.marker)
        .map(|point| &point.spawn)
        .ok_or_else(|| {
            format!(
                "Arrival '{}' not found in '{}'",
                arrival.marker, arrival.level
            )
        })?;
    let y = candidate
        .floor
        .placement_height_at(point.x, point.z)
        .ok_or_else(|| format!("No floor at arrival '{}'", arrival.marker))?;
    let pose = candidate
        .play_pose_on_floor(
            glam::Vec3::new(point.x, y, point.z),
            point.yaw_degrees.to_radians(),
            0.0,
        )
        .map_err(|problem| format!("Arrival '{}': {problem}", arrival.marker))?;
    candidate.reset_spawn_point(pose.eye, pose.yaw);
    candidate.entities_mut().apply_arrival_flags(arrival)?;
    Ok(())
}
