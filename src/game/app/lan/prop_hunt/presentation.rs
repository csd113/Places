//! The same anonymous projection drives movement prediction and display.
//! Slot zero denotes the local player only in this recipient's projection.

use super::{Body, FrameLoop, State, View, World};
use crate::engine::render::RenderCamera;

impl State {
    pub(super) fn visible_bodies(&self) -> Vec<Body> {
        self.local
            .into_iter()
            .chain(
                self.frame
                    .visible
                    .into_iter()
                    .zip(1_u8..=3)
                    .filter_map(|(entry, slot)| entry.map(|appearance| appearance.body(slot, 0.0))),
            )
            .collect()
    }
}

impl FrameLoop<'_> {
    pub(in crate::game::app) fn prop_hunt_camera(&self) -> Option<RenderCamera> {
        if self.prop_hunt_concealed() {
            return None;
        }
        let state = &self.multiplayer.hunt;
        if let View::Following { eye, yaw, pitch } = state.frame.view {
            return Some(RenderCamera::new(
                glam::Vec3::from_array(eye),
                yaw,
                pitch,
                self.settings.fov_degrees,
            ));
        }
        let local = state.local.filter(|body| body.disguise.is_some())?;
        let forms = self.current_level.as_ref()?.prop_hunt.as_deref()?;
        World {
            game: self.game,
            items: &self.items.world,
            forms,
            players: &state.visible_bodies(),
        }
        .camera(local, self.settings.fov_degrees)
    }

    pub(in crate::game::app) fn sync_hunt_avatars(&mut self, delta: f32) {
        if self.prop_hunt_concealed() {
            let state = &mut self.multiplayer.hunt;
            state.avatars.clear(self.renderer);
            state.humans.clear(self.renderer);
            return;
        }
        let third_person =
            self.multiplayer.hunt.local.is_some() && self.prop_hunt_camera().is_some();
        let Some(forms) = self
            .current_level
            .as_ref()
            .and_then(|loaded| loaded.prop_hunt.as_deref())
        else {
            return;
        };
        let state = &mut self.multiplayer.hunt;
        let mut visible = state.visible_bodies();
        visible.retain(|body| body.disguise.is_some() && (body.slot != 0 || third_person));
        let updated = state
            .humans
            .sync(self.renderer, state.frame.visible, delta)
            .and_then(|()| state.avatars.sync(self.renderer, forms, &visible));
        if let Err(error) = updated {
            self.hunt_problem(error);
        }
    }
}
