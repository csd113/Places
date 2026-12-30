//! Pure eligibility shared by the authoring panel and map admission.
//! A catalog id never grants access to all placements of the same model.

use crate::engine::assets::{AssetCatalog, AssetEntry, AssetType};
use crate::engine::level::PropDef;
use crate::engine::props::LoadedPropAsset;
use glam::Vec3;

/// The bounds of a rigid model in its actual authored orientation and scale.
/// Looking around never turns the disguise or changes its footprint.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub(crate) dimensions: Vec3,
    pub(super) anchor: Vec3,
}

impl Shape {
    /// The square player hull encloses the fixed, already rotated body.
    pub(crate) fn half(self) -> f32 {
        self.dimensions.x.max(self.dimensions.z) * 0.5
    }
}

fn fixed_scenery(entry: &AssetEntry) -> bool {
    // Only use data covered by the map's catalog digest. The optional
    // developer physics sidecar is not part of the playable package contract.
    if entry.tags.iter().any(|tag| tag == "placement:fitted") {
        return true;
    }
    if entry.tags.iter().any(|tag| tag == "placement:loose") {
        return false;
    }
    matches!(
        entry.category.as_deref(),
        None | Some(
            "Architectural"
                | "Architecture"
                | "Fixtures"
                | "HVAC"
                | "Landscape"
                | "Lighting"
                | "Structure"
                | "Terrain"
                | "Vegetation"
                | "Beach Nature"
                | "Beach Structures"
                | "Winter Snow Attachments"
                | "Utility"
                | "Frutiger Aero"
                | "Winter"
                | "Restroom"
                | "Gameplay"
        )
    )
}

/// Check the actual placement as well as its catalog entry. Unknown files,
/// architectural carriers and active mechanisms never enter the picker.
///
/// # Errors
/// Returns a reason the author can act on for an unsuitable placement.
pub fn model_path<'a>(catalog: &'a AssetCatalog, prop: &PropDef) -> Result<&'a str, String> {
    let entry = catalog
        .get(&prop.model)
        .ok_or("Missing from the installed catalog")?;
    if entry.asset_type.as_str() != AssetType::PROP {
        return Err("Choose a rigid prop from the installed catalog".into());
    }
    if fixed_scenery(entry) || prop.span.is_some() || prop.chimney_height.is_some() {
        return Err("Fixed architecture and fitted structures cannot be copied".into());
    }
    if prop.shadow_only {
        return Err("This placement casts shadows without a visible model".into());
    }
    if prop.is_physics_movable() || prop.float.is_some() {
        return Err("Use a stationary placement so every player can copy the same pose".into());
    }
    if prop.animated_door.is_some()
        || prop.escalator.is_some()
        || prop.electrical_panel.is_some()
        || prop.light_switch.is_some()
        || prop.switch_group.is_some()
        || prop.horde_reward.is_some()
        || !prop.lights.is_empty()
    {
        return Err(
            "Doors, mechanisms, controls and attached lights are fixed to the scene".into(),
        );
    }
    if prop.feltling.is_some()
        || prop.tall_guest.is_some()
        || prop.character_texture.is_some()
        || prop.feltling_costume.is_some()
    {
        return Err("This placement requires a character rig".into());
    }
    if !prop.scale.is_finite() || prop.scale <= 0.0 || !prop.orientation().is_finite() {
        return Err("The placement needs a finite pose and positive scale".into());
    }
    entry
        .model
        .as_deref()
        .filter(|path| !path.is_empty())
        .ok_or_else(|| "No installed mesh for this catalog entry".into())
}

/// Measure transformed vertices instead of rotating the box. In particular
/// a pitched object should rest on its lowest vertex.
///
/// # Errors
/// Rejects placements whose actual mesh cannot become a player body.
pub fn measure(prop: &PropDef, asset: &LoadedPropAsset) -> Result<Shape, String> {
    let model = &asset.model;
    if model.is_animatable() || !model.morph_targets.is_empty() {
        return Err("Animated, skinned or deforming meshes cannot hold a fixed pose".into());
    }
    if model.indices.is_empty() || model.submeshes.is_empty() {
        return Err("This mesh has no visible triangles".into());
    }
    if prop
        .material_overrides
        .keys()
        .chain(prop.emission_overrides.keys())
        .any(|slot| !model.submeshes.iter().any(|part| part.material == *slot))
    {
        return Err("A material or emission override names a missing mesh slot".into());
    }
    let rotation = prop.orientation();
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for vertex in &model.vertices {
        let p = rotation.mul_vec3(Vec3::from_array(vertex.pos));
        if !p.is_finite() {
            return Err("This model has a non-finite pose".into());
        }
        min = min.min(p);
        max = max.max(p);
    }
    let scale = prop.scale;
    let dimensions = Vec3::new(
        (max.x - min.x) * scale,
        (max.y - min.y) * scale,
        (max.z - min.z) * scale,
    );
    let base = crate::engine::representation::foot_anchor(min, max);
    let anchor = Vec3::new(base.x * scale, base.y * scale, base.z * scale);
    if !anchor.is_finite() || !dimensions.is_finite() || dimensions.min_element() <= 0.0 {
        return Err("This model has no usable volume at its placed scale".into());
    }
    if dimensions.max_element() > 4.0 {
        return Err(
            "The placed model exceeds the 4 m player limit. Reduce its placed scale".into(),
        );
    }
    if dimensions.y < 0.06 || dimensions.x.max(dimensions.z) < 0.06 {
        return Err("The placed model is too small for a 6 cm player body".into());
    }
    Ok(Shape { dimensions, anchor })
}
