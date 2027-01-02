//! Player attachment for the renderer's shared local-light path.

use glam::Vec3;

use crate::engine::render::Renderer;

pub fn update(
    renderer: &mut Renderer,
    enabled: bool,
    eye: Vec3,
    yaw: f32,
    pitch: f32,
    observe: impl FnOnce(&mut dyn FnMut(&str, Vec3) -> f32),
) {
    let attachment = enabled.then(|| {
        let forward = Vec3::new(
            yaw.sin() * pitch.cos(),
            pitch.sin(),
            -yaw.cos() * pitch.cos(),
        );
        let right = Vec3::new(yaw.cos(), 0.0, yaw.sin());
        (eye, forward, right)
    });
    renderer.update_flashlight(attachment, observe);
}
