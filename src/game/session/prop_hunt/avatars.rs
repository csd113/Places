//! Only bodies selected for the viewer are installed. No team or player
//! identity is attached to a disguise. The renderer atomically replaces a
//! live key after admitting the new mesh, textures and draw reservations.

use super::{Body, SLOTS, World, shape};
use crate::engine::prop_hunt::Forms;
use crate::engine::render::{RenderCamera, Renderer, RuntimeInstance};
use glam::Vec3;

#[derive(Default)]
pub(in crate::game) struct Avatars {
    forms: [Option<u32>; SLOTS],
}

fn key(slot: usize) -> u64 {
    // Disjoint from player mannequins, tools, dropped items and commands.
    (u64::MAX - 2_000).saturating_sub(u64::try_from(slot).unwrap_or(u64::MAX))
}

impl Avatars {
    pub(in crate::game) fn clear(&mut self, renderer: &mut Renderer) {
        for (slot, form) in self.forms.iter_mut().enumerate() {
            if form.take().is_some() {
                let _removed = renderer.despawn_runtime_model(key(slot));
            }
        }
    }

    pub(in crate::game) fn sync(
        &mut self,
        renderer: &mut Renderer,
        forms: &Forms,
        bodies: &[Body],
    ) -> Result<(), String> {
        let mut desired = [None; SLOTS];
        for body in bodies {
            let Some(index) = body.disguise else { continue };
            if !body.valid() {
                return Err("Invalid player pose for a disguise".into());
            }
            let form = forms
                .get(index)
                .ok_or("Unknown disguise in the current level")?;
            let entry = desired
                .get_mut(usize::from(body.slot))
                .ok_or("Invalid avatar slot")?;
            if entry
                .replace((index, form, Vec3::from_array(body.feet)))
                .is_some()
            {
                return Err("The same disguise slot was sent twice".into());
            }
        }
        for (slot, (current, next)) in self.forms.iter_mut().zip(desired).enumerate() {
            let Some((index, form, feet)) = next else {
                if current.take().is_some() {
                    let _removed = renderer.despawn_runtime_model(key(slot));
                }
                continue;
            };
            let position = form.at_feet(feet).to_array();
            let rotation = form.orientation.to_array();
            if *current == Some(index)
                && renderer.set_runtime_model_pose(key(slot), position, rotation)
            {
                continue;
            }
            if !renderer.spawn_runtime_instance(
                key(slot),
                RuntimeInstance {
                    asset: &form.asset,
                    model: &form.model,
                    position,
                    rotation,
                    scale: form.scale,
                    occludes: form.occludes,
                },
            ) {
                return Err("The renderer could not install this disguise".into());
            }
            *current = Some(index);
        }
        Ok(())
    }
}

impl World<'_> {
    /// First person when the camera has too little clearance to leave the
    /// copied object. Hunters and ordinary players never get this extra view.
    pub(in crate::game) fn camera(&self, actor: Body, fov_degrees: f32) -> Option<RenderCamera> {
        self.shoulder_view(actor, fov_degrees)
            .map(|(camera, _)| camera)
    }

    /// Move the reticle just outside the object's projected width. A centre
    /// orbit looks straight into the model, hiding the next usable object.
    /// Both parts of the arm must clear the same live world as the viewer.
    pub(super) fn shoulder_view(
        &self,
        actor: Body,
        fov_degrees: f32,
    ) -> Option<(RenderCamera, Vec3)> {
        let form = self.forms.get(actor.disguise?)?;
        if !actor.valid() {
            return None;
        }
        let body = shape(self.forms, actor.disguise)?;
        let eye = actor.eye(body);
        let size = form.shape.dimensions;
        let (sin, cos) = actor.yaw.sin_cos();
        let width = cos.abs().mul_add(size.x, sin.abs() * size.z);
        let lateral = width.mul_add(0.5, 0.08);
        let pivot = Vec3::new(
            lateral.mul_add(cos, eye.x),
            eye.y,
            lateral.mul_add(sin, eye.z),
        );
        let resolve = |start, end, radius| {
            let limit = self.game.camera_sweep(start, end, radius);
            self.items
                .camera_sweep(start, limit, radius)
                .unwrap_or(start)
        };
        // A large off-centre arm would put the reticle beyond the player's
        // physical reach. The first person view stays usable in that case.
        if lateral > crate::engine::physics::PICKUP_REACH * 0.5
            || resolve(eye, pivot, (size.y * 0.25).clamp(0.01, 0.12)).distance(pivot) > 0.001
        {
            return None;
        }
        let camera = crate::game::representation::follow_camera(
            pivot,
            size,
            actor.yaw,
            actor.pitch,
            fov_degrees,
            resolve,
        );
        (camera.position.distance(pivot) > body.half + 0.05).then_some((camera, pivot))
    }
}
