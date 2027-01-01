//! Both lift and named arrivals use the private candidate world before installation.
use super::{FrameLoop, loading};
use crate::game::checkpoint::Snapshot;

impl FrameLoop<'_> {
    pub(super) fn elevator_notice(&mut self, problem: &str) {
        self.ui_state.clear_status();
        self.subtitles.push("ELEVATOR".into(), &[problem.into()]);
        crate::engine::logging::warn(problem);
    }
    pub(super) fn sync_mechanisms(&mut self) {
        self.renderer.sync_doors(self.game.doors());
        self.renderer
            .sync_elevators(self.game.entities().elevators());
        self.renderer
            .sync_electrical_panels(self.game.entities().electrical_panels());
    }
    pub(super) fn prepare_arrival(
        &self,
        prepared: &mut loading::PreparedWorld,
        play_here: Option<crate::game::play_spawn::Pose>,
    ) -> Result<(Option<Box<crate::game::Game>>, Option<Snapshot>), String> {
        let collision = std::mem::take(&mut prepared.collision);
        let mut candidate = crate::game::Game::from_prepared(
            crate::game::installed_spawn(&prepared.loaded.level, collision.floor()),
            prepared.loaded.level.spawn.yaw_degrees.to_radians(),
            collision,
        );
        prepared
            .cargo
            .restore_world(&mut candidate, &prepared.loaded.level.id)?;
        if let Some(arrival) = &self.elevator_arrival {
            candidate.arrive_elevator_from(arrival)?;
        }
        if let Some(arrival) = &self.linked_arrival {
            let level = &prepared.loaded.level;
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
        }
        if let Some(pose) = play_here {
            candidate.apply_play_pose(pose)?;
            crate::engine::logging::event(format!(
                "[editor-play-here] eye={:?} yaw={} pitch={}",
                pose.eye, pose.yaw, pose.pitch
            ));
        }
        if let Some(items) = prepared.physical.as_mut() {
            items.world.sync_context(
                super::item_runtime::player_context(&candidate),
                candidate.door_colliders(),
            );
            prepared
                .cargo
                .restore_items(items, &prepared.loaded.level.id)?;
            if !items
                .world
                .player_pose_clear(super::item_runtime::player_context(&candidate))
            {
                if play_here.is_some() {
                    return Err("Play here: a standing player overlaps a physical prop".into());
                }
                return Err("Arrival is obstructed by a physical item; departure retained".into());
            }
        }
        prepared.cargo.validate_arrivals(
            &candidate,
            prepared.physical.as_ref(),
            &prepared.loaded.level.id,
        )?;
        Ok((Some(Box::new(candidate)), None))
    }
}
