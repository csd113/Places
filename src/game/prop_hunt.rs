//! Player bodies for Prop Hunt. Session identity, teams and clocks belong to
//! the host. These queries take an authoritative snapshot and never move the
//! local camera or mutate either player while considering an action.

mod aim;
mod avatars;
mod fit;

pub(super) use avatars::Avatars;

use super::{Game, Stance, player_shape::PlayerShape};
use crate::engine::physics::ItemWorld;
use crate::engine::prop_hunt::Forms;
use glam::Vec3;

const SLOTS: usize = 4;

/// Position and look are independent from the disguise's authored rotation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Body {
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

pub(super) struct World<'a> {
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
    pub(super) fn apply_disguise(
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

    pub(super) fn clear_disguise(&mut self) {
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
