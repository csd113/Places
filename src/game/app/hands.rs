use super::{AppState, FrameLoop};
use crate::game::{player_model::HandAction, tools::EquippedTool};

impl FrameLoop<'_> {
    pub(super) fn sync_player_hands(&mut self, tool: EquippedTool, delta: f32) -> HandAction {
        let held = self.items.world.held();
        let action = HandAction::sample(self.game, held, tool, delta);
        let local =
            self.bench.camera_position_override().is_none() && !self.cinematic_controls_blocked();
        let mut targets = action.presentation(
            tool,
            self.game.view_position(),
            self.game.view_direction(),
            self.game,
            local,
        );
        let shareable = action.valid(tool, targets.eye);
        if !shareable {
            targets.animated_bounds = held.and_then(|key| self.items.world.body_bounds(key));
        }
        let allowed = self.game.app_state() == AppState::Playing
            && local
            && !action.hides_tool()
            && !self.console.is_open();
        let view = if allowed && tool != EquippedTool::Holstered {
            let colour = self
                .multiplayer
                .presence
                .local_colour(self.settings.player_colour);
            self.game.tool_view_pose(
                self.select_frame_camera(),
                colour,
                true,
                self.renderer.drawable_size(),
            )
        } else {
            None
        };
        self.console_runtime
            .player_model
            .pose_hands(self.renderer, targets, view);
        if let Some(id) = self.console_runtime.representation.mannequin_id() {
            targets.local = local && !self.console_runtime.representation.is_third_person();
            let _posed = self.renderer.set_player_hands(id, targets);
        }
        // Console-only props have no replica at the other end of the link.
        if shareable {
            action
        } else {
            HandAction::default()
        }
    }

    pub(super) fn sync_world_tools(&mut self, remote_frames_active: bool) {
        let remote_scene = self
            .multiplayer
            .remote_scene
            .as_ref()
            .filter(|_| remote_frames_active);
        let bars = if let Some(scene) = remote_scene {
            crate::game::companion_tool::sync_holders(self.renderer, true, |slot| {
                scene.crowbar(slot)
            })
        } else {
            crate::game::companion_tool::sync(self.game.entities(), self.renderer)
        };
        if let Err(problem) = bars {
            crate::engine::logging::warn_once("companion-tool", problem);
        }
        self.multiplayer.presence.sync_tool(self.renderer);
        for link in &mut self.multiplayer.others {
            link.presence.sync_tool(self.renderer);
        }
        self.items.carry.sync_replicas(
            self.renderer,
            &self.items.world,
            self.game.entities(),
            remote_scene
                .into_iter()
                .flat_map(crate::game::multiplayer::scene::RemoteScene::carried),
        );
        if let Some(scene) = remote_scene {
            self.items
                .pistol
                .sync_holders(self.renderer, true, scene.pistols());
        } else {
            self.items.pistol.sync_npcs(
                self.game.entities(),
                self.renderer,
                self.multiplayer
                    .horde_scene
                    .as_ref()
                    .and_then(crate::game::multiplayer::horde::Scene::active_robot),
            );
        }
    }
}
