//! Static stock and fitting for the Home extractor hood.

use glam::{Mat4, Quat, Vec3};

use crate::engine::gltf::PropModel;
use crate::engine::level::{LevelDef, PropDef};
use crate::engine::materials::AlphaMode;
use crate::engine::spatial::Aabb;

pub const MODEL: &str = "home:extractor_hood";
pub const BODY_PATH: &str = "environments/home/props/extractor_hood.glb";
pub const DUCT_ID: &str = "home:extractor_hood_duct";
pub const DUCT_PATH: &str = "environments/home/props/extractor_hood_duct.glb";

const SLEEVE_TOP: f32 = 0.43;
const DUCT_BOTTOM: f32 = 0.395;
const DEFAULT_HEIGHT: f32 = 0.90;
const MAX_HEIGHT: f32 = 4.0;
const BODY_BOUNDS: Aabb = Aabb {
    min: [-0.30, 0.0, -0.23],
    max: [0.30, SLEEVE_TOP, 0.23],
};
const DUCT_BOUNDS: Aabb = Aabb {
    min: [-0.0925, 0.0, -0.191],
    max: [0.0925, 1.0, -0.039],
};

#[derive(Clone, Copy)]
pub struct Duct {
    height: f32,
}

impl Duct {
    pub const fn height(self) -> f32 {
        self.height
    }

    /// The narrower stock overlaps the fixed sleeve by 35 mm. Only stock Y
    /// changes, keeping its horizontal fit and the entire hood body intact.
    pub fn local_transform(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(
            Vec3::new(1.0, self.height - DUCT_BOTTOM, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, DUCT_BOTTOM, 0.0),
        )
    }

    pub fn world_transform(self, body_transform: Mat4) -> Mat4 {
        body_transform.mul_mat4(&self.local_transform())
    }

    pub fn bounds(self, body_transform: Mat4) -> Aabb {
        let transform = self.world_transform(body_transform);
        let mut bounds = Aabb::EMPTY;
        for x in [DUCT_BOUNDS.min[0], DUCT_BOUNDS.max[0]] {
            for y in [DUCT_BOUNDS.min[1], DUCT_BOUNDS.max[1]] {
                for z in [DUCT_BOUNDS.min[2], DUCT_BOUNDS.max[2]] {
                    bounds.expand(transform.transform_point3(Vec3::new(x, y, z)).to_array());
                }
            }
        }
        bounds
    }
}

pub fn duct(prop: &PropDef) -> Option<Duct> {
    (prop.model == MODEL).then(|| Duct {
        height: prop.chimney_height.unwrap_or(DEFAULT_HEIGHT),
    })
}

pub fn present(level: &LevelDef) -> bool {
    level.props.iter().any(|prop| prop.model == MODEL)
}

pub fn validate_placement(index: usize, prop: &PropDef) -> Result<(), String> {
    let Some(duct) = duct(prop) else {
        return if prop.chimney_height.is_some() {
            Err(format!("Prop {index} chimney_height belongs to {MODEL}"))
        } else {
            Ok(())
        };
    };
    if !(SLEEVE_TOP..=MAX_HEIGHT).contains(&duct.height()) {
        return Err(format!(
            "Prop {index} chimney height must be {SLEEVE_TOP:.2} to {MAX_HEIGHT:.2} m above the hood underside"
        ));
    }
    if prop.pitch_degrees != 0.0
        || prop.roll_degrees != 0.0
        || prop.span.is_some()
        || prop.solid
        || prop.physics.is_some()
        || prop.float.is_some()
        || prop.shadow_only
        || prop.animated_door.is_some()
        || prop.escalator.is_some()
        || prop.electrical_panel.is_some()
        || prop.character_texture.is_some()
        || !prop.components.is_empty()
        || !prop.bindings.is_empty()
        || !prop.lights.is_empty()
    {
        return Err(format!(
            "Prop {index} extractor hood requires upright, non-solid static scenery"
        ));
    }
    Ok(())
}

/// Reject mismatched stock during publication, so the compiled ceiling fit
/// uses the same metre-space contract as the editor.
pub fn validate_models(assets: &mut super::PropAssets) -> Result<(), String> {
    for (path, expected) in [(BODY_PATH, BODY_BOUNDS), (DUCT_PATH, DUCT_BOUNDS)] {
        let asset = assets.resolve(path)?;
        if !matches_stock(&asset.model)
            || !asset.model.bounds().is_some_and(|(min, max)| {
                min.into_iter()
                    .chain(max)
                    .zip(expected.min.into_iter().chain(expected.max))
                    .all(|(actual, reference)| (actual - reference).abs() <= 0.000_02)
            })
        {
            return Err(format!(
                "Extractor hood model '{path}' needs opaque fixed geometry with its authored metre-space bounds"
            ));
        }
    }
    Ok(())
}

fn matches_stock(model: &PropModel) -> bool {
    !model.indices.is_empty()
        && model.skin.is_none()
        && model.animations.is_empty()
        && model.morph_targets.is_empty()
        && model
            .submeshes
            .iter()
            .all(|submesh| submesh.alpha.mode == AlphaMode::Opaque)
}

#[cfg(test)]
#[path = "../tests/extractor_hood.rs"]
mod tests;
