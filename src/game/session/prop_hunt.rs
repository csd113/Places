//! Player bodies for Prop Hunt. Session identity, teams and clocks belong to
//! the host. These queries take an authoritative snapshot and never move the
//! local camera or mutate either player while considering an action.

mod aim;
mod avatars;
mod fit;

pub(in crate::game) use avatars::Avatars;

use super::{Game, Stance, player_shape::PlayerShape};
use crate::engine::physics::ItemWorld;
use crate::engine::prop_hunt::Forms;
use glam::Vec3;

const SLOTS: usize = 4;

/// Position and look are independent from the disguise's authored rotation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::game) struct Body {
    pub slot: u8,
    pub feet: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub disguise: Option<u32>,
}

impl Body {
    fn valid(self) -> bool {
        usize::from(self.slot) < SLOTS
            && Vec3::from_array(self.feet).is_finite()
            && self.yaw.is_finite()
            && self.pitch.is_finite()
    }

    fn eye(self, shape: PlayerShape) -> Vec3 {
        let [x, y, z] = self.feet;
        Vec3::new(x, y + shape.eye, z)
    }
}

pub(in crate::game) struct World<'a> {
    pub game: &'a Game,
    pub items: &'a ItemWorld,
    pub forms: &'a Forms,
    pub players: &'a [Body],
}

fn shape(forms: &Forms, disguise: Option<u32>) -> Option<PlayerShape> {
    let Some(index) = disguise else {
        return Some(PlayerShape::human());
    };
    let measured = forms.get(index)?.shape;
    let dimensions = measured.dimensions;
    // The controller uses a square hull. Its axes stay fixed while the
    // camera turns, so the smallest containing square suffices.
    Some(PlayerShape {
        half: measured.half(),
        height: dimensions.y,
        eye: (dimensions.y * 0.9).clamp(0.04, dimensions.y - 0.01),
    })
}

impl Game {
    /// Apply only host-authorised forms from the current verified level.
    /// Keep the console model and its identity separate from round state.
    pub(in crate::game) fn apply_disguise(
        &mut self,
        forms: &Forms,
        disguise: Option<u32>,
    ) -> Result<(), String> {
        let Some(index) = disguise else {
            self.clear_disguise();
            return Ok(());
        };
        let body = shape(forms, Some(index)).ok_or("The host selected an unavailable disguise")?;
        if self.form_model.is_some() {
            return Err("Leave the current player form before entering Prop Hunt".into());
        }
        self.prop_hunt_disguised = true;
        self.player_shape = Some(body);
        self.set_hunt_eye(body);
        Ok(())
    }

    pub(in crate::game) fn clear_disguise(&mut self) {
        if self.prop_hunt_disguised {
            self.prop_hunt_disguised = false;
            self.player_shape = None;
            self.set_hunt_eye(PlayerShape::human());
        }
    }

    fn set_hunt_eye(&mut self, body: PlayerShape) {
        self.stance = Stance::Standing;
        self.duck_fraction = 0.0;
        self.eye_offset_current = body.eye;
        self.step_eye_lag = 0.0;
        self.climbing = None;
        self.sync_eye();
    }
}

impl Game {
    pub(in crate::game) const fn suppress_hunt_interaction(&mut self) {
        self.interact_pressed = false;
        self.interact_latched = true;
    }

    pub(in crate::game) fn reset_hunt_player(&mut self, feet: [f32; 3], yaw: f32) {
        self.clear_disguise();
        let [x, y, z] = feet;
        self.clear_run_state(
            glam::Vec3::new(x, y + crate::game::EYE_HEIGHT, z),
            yaw,
            true,
        );
        self.reseed_trigger_inside();
    }

    pub(in crate::game) fn place_hunt_body(&mut self, body: Body) {
        let [x, y, z] = body.feet;
        self.player_position.x = x;
        self.player_position.z = z;
        self.step_eye_lag = 0.0;
        self.set_feet_y(y);
        self.player_yaw = body.yaw;
        self.player_pitch = body.pitch;
        self.horizontal_velocity = glam::Vec2::ZERO;
        self.vertical_velocity = 0.0;
        self.last_command_velocity = glam::Vec3::ZERO;
        self.vertical_accumulator = 0.0;
        self.movement_accumulator = 0.0_f64;
        self.movement_input = crate::game::input::InputState::default();
        self.locomotion = crate::engine::scene::LocomotionSnapshot::default();
        self.refresh_ground_support();
        // Support probing may snap sub-millimetre floor contacts. Preserve
        // the exact accepted feet for a locked spawn acknowledgement.
        self.set_feet_y(y);
    }
}
