//! The local player's world mannequin. Controller, appearance and physical death
//! are separate owners. Only the rendered mannequin and its tool are posed here.
use glam::{Mat4, Quat, Vec3};

pub(crate) mod gesture;
mod hands;
pub(in crate::game) mod ladder;
pub(in crate::game) mod world_tool;
pub(crate) use hands::HandAction;

use super::{AppState, Game, player_colour::PlayerColour};
use crate::engine::{
    physics::ItemWorld,
    render::{RenderCamera, Renderer},
    scene::PlayerWave,
};

/// Reserved local visual identity shared by the camera and the world view.
pub const PLAYER_MODEL_ID: &str = "player:avatar:local";

#[derive(Clone, Copy)]
struct DeathView {
    eye: Vec3,
    forward: Vec3,
    up: Vec3,
}
impl DeathView {
    fn capture(head: Mat4, eye: Vec3, forward: Vec3) -> Result<Self, String> {
        if !head.is_finite() || head.determinant().abs() < 1.0e-8 {
            return Err("The player head has no valid physical camera pose".into());
        }
        let inverse = head.inverse();
        Ok(Self {
            eye: inverse.transform_point3(eye),
            forward: inverse.transform_vector3(forward),
            up: inverse.transform_vector3(Vec3::Y),
        })
    }
    fn camera(self, head: Mat4, fov: f32) -> RenderCamera {
        RenderCamera::from_basis(
            head.transform_point3(self.eye),
            head.transform_vector3(self.forward),
            head.transform_vector3(self.up),
            fov,
        )
    }
}

#[derive(Default)]
enum Life {
    #[default]
    Alive,
    Ragdoll(DeathView),
    /// A refused handoff is diagnosed once; it never silently revives health.
    Unavailable,
}

#[derive(Default)]
pub struct PlayerModel {
    tool: world_tool::WorldTool,
    view_tool: Option<crate::engine::tools::ToolViewPose>,
    serial: Option<(u64, u64)>,
    wave_request: Option<(u64, u64)>,
    spawned: bool,
    pose: MannequinFit,
    colour: Option<PlayerColour>,
    life: Life,
    head: Option<Mat4>,
    camera: Option<RenderCamera>,
}

#[derive(Default)]
pub(in crate::game) struct MannequinFit {
    scale: f32,
    anchor: Vec3,
}

impl MannequinFit {
    pub(in crate::game) fn spawn(
        renderer: &mut Renderer,
        id: &str,
        feet: Vec3,
        facing: f32,
    ) -> Result<Self, String> {
        let info = renderer.runtime_model_info("mannequin")?;
        let [x0, y0, z0] = info.bounds.0;
        let [x1, y1, z1] = info.bounds.1;
        let height = y1 - y0;
        if !height.is_finite() || height <= 0.0 {
            return Err("The player mannequin has invalid measured bounds".into());
        }
        let scale = crate::engine::collision::PLAYER_HEIGHT / height;
        if !(0.25..=3.0).contains(&scale) {
            return Err("The player mannequin is outside the supported humanoid scale".into());
        }
        let fit = Self {
            scale,
            anchor: Vec3::new(
                f32::midpoint(x0, x1) * scale,
                y0 * scale,
                f32::midpoint(z0, z1) * scale,
            ),
        };
        let (position, yaw) = fit.world_pose(feet, facing);
        renderer.spawn_runtime_character(
            id,
            "mannequin",
            position.to_array(),
            yaw.to_degrees(),
            fit.scale,
        )?;
        Ok(fit)
    }

    pub(in crate::game) fn world_pose(&self, feet: Vec3, facing: f32) -> (Vec3, f32) {
        let yaw = std::f32::consts::PI - facing;
        let anchor = Quat::from_rotation_y(yaw).mul_vec3(self.anchor);
        (
            Vec3::new(feet.x - anchor.x, feet.y - anchor.y, feet.z - anchor.z),
            yaw,
        )
    }

    pub(in crate::game) fn wave(renderer: &mut Renderer, id: &str) -> bool {
        renderer.set_player_wave(id, PlayerWave::Start)
    }
}

impl PlayerModel {
    pub(in crate::game) const fn is_spawned(&self) -> bool {
        self.spawned
    }

    pub(in crate::game) const fn request_wave(&mut self, game: &Game) {
        self.wave_request = Some(model_serial(game));
    }

    pub(in crate::game) fn take_wave_request(&mut self, game: &Game) -> bool {
        self.wave_request.take() == Some(model_serial(game))
    }

    pub(in crate::game) fn start_wave(&self, renderer: &mut Renderer) -> bool {
        self.spawned
            && matches!(self.life, Life::Alive)
            && MannequinFit::wave(renderer, PLAYER_MODEL_ID)
    }

    pub(in crate::game) fn cancel_wave(&mut self, renderer: &mut Renderer) {
        self.wave_request = None;
        if self.spawned {
            let _cancelled = renderer.set_player_wave(PLAYER_MODEL_ID, PlayerWave::Cancel);
        }
    }

    pub fn reset(&mut self, renderer: &mut Renderer, world: &mut ItemWorld) {
        self.tool.clear(renderer);
        if self.spawned {
            renderer.cancel_ragdoll(PLAYER_MODEL_ID, world);
            let _removed = renderer.despawn_runtime_character(PLAYER_MODEL_ID);
        }
        *self = Self::default();
    }

    fn spawn(&mut self, game: &Game, renderer: &mut Renderer) -> Result<(), String> {
        self.pose = MannequinFit::spawn(renderer, PLAYER_MODEL_ID, feet(game), game.player_yaw)?;
        self.spawned = true;
        self.colour = None;
        Ok(())
    }

    fn pose(&self, game: &Game) -> (Vec3, f32) {
        self.pose.world_pose(feet(game), game.player_yaw)
    }

    /// Runs before the shared solver. Normal movement retains its own body;
    /// death removes that proxy and transfers velocity exactly once.
    /// # Errors
    /// Reports missing assets, invalid rigs or exhausted shared scene/physics budgets.
    pub fn sync(
        &mut self,
        game: &Game,
        colour: PlayerColour,
        delta: f32,
        renderer: &mut Renderer,
        world: &mut ItemWorld,
    ) -> Result<(), String> {
        let serial = model_serial(game);
        if self.serial != Some(serial) {
            self.reset(renderer, world);
            self.serial = Some(serial);
        }
        if !matches!(
            game.app_state(),
            AppState::Playing | AppState::Paused | AppState::PauseSettings
        ) || game.form_model().is_some()
        {
            self.reset(renderer, world);
            return Ok(());
        }
        if !game.player_is_dead() && !matches!(self.life, Life::Alive) {
            self.reset(renderer, world);
            self.serial = Some(serial);
        }
        if !self.spawned {
            self.spawn(game, renderer)?;
        }
        if self.colour != Some(colour) {
            if !renderer.set_runtime_character_tint(PLAYER_MODEL_ID, colour.linear_rgb()) {
                return Err("The player mannequin colour could not be applied".into());
            }
            self.colour = Some(colour);
        }
        if matches!(self.life, Life::Alive) {
            let (position, yaw) = self.pose(game);
            let _moved = renderer.set_runtime_character_pose(
                PLAYER_MODEL_ID,
                position.to_array(),
                Quat::from_rotation_y(yaw).to_array(),
            );
            let _posed = renderer
                .set_runtime_character_locomotion(PLAYER_MODEL_ID, game.locomotion_snapshot());
            let _clock = renderer.set_runtime_character_frame_delta(PLAYER_MODEL_ID, delta);
            if game.player_is_dead() {
                self.cancel_wave(renderer);
                self.life = Life::Unavailable;
                let head = renderer
                    .character_socket_transform(PLAYER_MODEL_ID, "head")
                    .ok_or("The player mannequin has no head socket")?;
                let view = DeathView::capture(head, game.view_position(), game.view_direction())?;
                renderer.start_ragdoll_from_body(PLAYER_MODEL_ID, world, game.player_velocity())?;
                let _released = world.release_held_for_reset();
                self.life = Life::Ragdoll(view);
            }
        }
        Ok(())
    }

    /// Resolves the actual current head after bone physics/animation publication.
    /// First-person body hiding also applies during death; other camera owners
    /// may explicitly present this world model without moving the controller.
    pub fn refresh(&mut self, game: &Game, renderer: &mut Renderer, fov: f32, external_view: bool) {
        self.head = renderer.character_socket_transform(PLAYER_MODEL_ID, "head");
        self.camera = match (&self.life, self.head) {
            (Life::Ragdoll(view), Some(head)) => {
                let mut camera = view.camera(head, fov);
                camera.position = game.camera_sweep(head.w_axis.truncate(), camera.position, 0.06);
                Some(camera)
            }
            (Life::Alive | Life::Unavailable, _) | (Life::Ragdoll(_), None) => None,
        };
        let _visibility = renderer.set_runtime_character_visible(PLAYER_MODEL_ID, external_view);
        if external_view && matches!(self.life, Life::Alive) {
            self.tool.sync(renderer, PLAYER_MODEL_ID, None);
        } else {
            self.tool.hide(renderer);
        }
    }

    #[must_use]
    pub const fn camera(&self) -> Option<RenderCamera> {
        self.camera
    }

    #[must_use]
    pub fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({"id":PLAYER_MODEL_ID,"model":"mannequin","spawned":self.spawned,"colour":self.colour,"ragdoll":matches!(self.life,Life::Ragdoll(_)),"head":self.head,"camera":self.camera.map(|camera|serde_json::json!({"position":camera.position,"yaw":camera.yaw,"pitch":camera.pitch,"up":camera.up}))})
    }
}

const fn model_serial(game: &Game) -> (u64, u64) {
    (game.entities().generation(), game.reset_count())
}

const fn feet(game: &Game) -> Vec3 {
    Vec3::new(
        game.player_position.x,
        game.feet_y(),
        game.player_position.z,
    )
}
