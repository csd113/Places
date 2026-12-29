//! Map-owned tool inventory and tuning. Omission grants no tools.
use serde::{Deserialize, Serialize};

pub const CROWBAR_MODEL: &str = "shared/tools/crowbar.glb";
pub const TOOL_ARM_MODEL: &str = "shared/tools/right_arm.glb";

#[derive(Clone, Copy, PartialEq)]
pub enum ToolViewKind {
    Crowbar,
    Pistol { slide_back: f32, magazine_down: f32 },
}

#[derive(Clone, Copy, PartialEq)]
pub struct ToolViewPose {
    pub kind: ToolViewKind,
    pub grip: glam::Vec3,
    pub rotation: glam::Quat,
    pub eye: glam::Vec3,
    pub arm_tint: [f32; 3],
}

impl ToolViewPose {
    /// The slide and magazine meshes share the frame's origin and orientation.
    /// Apply their travel in that frame for both camera and world assemblies.
    pub(crate) fn pistol_parts(self) -> Option<[[f32; 3]; 2]> {
        let ToolViewKind::Pistol {
            slide_back,
            magazine_down,
        } = self.kind
        else {
            return None;
        };
        let position = |local| {
            let offset = self.rotation.mul_vec3(local);
            [
                self.grip.x + offset.x,
                self.grip.y + offset.y,
                self.grip.z + offset.z,
            ]
        };
        Some([
            position(glam::Vec3::new(0.0, 0.0, slide_back)),
            position(glam::Vec3::new(0.0, -magazine_down, 0.0)),
        ])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolSettings {
    pub crowbar: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pistol: bool,
    pub damage_hp: u16,
    pub reach_m: f32,
    pub swings_per_second: f32,
}

impl Default for ToolSettings {
    fn default() -> Self {
        Self {
            crowbar: false,
            pistol: false,
            damage_hp: 2,
            reach_m: 1.75,
            swings_per_second: 1.8,
        }
    }
}

impl ToolSettings {
    /// # Errors
    /// Rejects invalid tuning even when this map currently grants no tool.
    pub fn validate(self) -> Result<(), String> {
        if self.damage_hp == 0 {
            return Err("Tool damage must be positive whole HP".into());
        }
        if !self.reach_m.is_finite() || !(0.1..=4.0).contains(&self.reach_m) {
            return Err("Tool reach must be finite and within 0.1..=4 metres".into());
        }
        if !self.swings_per_second.is_finite() || !(0.25..=5.0).contains(&self.swings_per_second) {
            return Err("Tool swing speed must be finite and within 0.25..=5 swings/second".into());
        }
        Ok(())
    }
}
