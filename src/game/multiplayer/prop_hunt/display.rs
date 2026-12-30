//! Anonymous mannequins use the same measured fit as other LAN visitors.
//! A display slot has no link to a connection, a role or a roster entry.

use super::Appearance;
use crate::engine::render::Renderer;
use crate::game::player_model::MannequinFit;
use glam::{Quat, Vec3};

const NAMES: [&str; 3] = ["@hunt-body-1", "@hunt-body-2", "@hunt-body-3"];

#[derive(Default)]
pub struct Humans([Option<MannequinFit>; 3]);

impl Humans {
    pub fn clear(&mut self, renderer: &mut Renderer) {
        for (fit, id) in self.0.iter_mut().zip(NAMES) {
            if fit.take().is_some() {
                let _removed = renderer.despawn_runtime_character(id);
            }
        }
    }

    pub fn sync(
        &mut self,
        renderer: &mut Renderer,
        visible: [Option<Appearance>; 3],
        delta: f32,
    ) -> Result<(), String> {
        for ((fit, id), body) in self.0.iter_mut().zip(NAMES).zip(visible) {
            let Some(appearance) = body.filter(|a| a.placement.is_none()) else {
                if fit.take().is_some() {
                    let _removed = renderer.despawn_runtime_character(id);
                }
                continue;
            };
            let feet = Vec3::from_array(appearance.feet);
            if let Some(active) = fit {
                let (position, yaw) = active.world_pose(feet, appearance.yaw);
                if !renderer.set_runtime_character_pose(
                    id,
                    position.to_array(),
                    Quat::from_rotation_y(yaw).to_array(),
                ) {
                    return Err("Prop Hunt could not update a visible player".into());
                }
            } else {
                *fit = Some(MannequinFit::spawn(renderer, id, feet, appearance.yaw)?);
            }
            let _advanced = renderer.set_runtime_character_frame_delta(id, delta);
        }
        Ok(())
    }
}
