//! Explicit new Physics Prop placement is separate from ordinary scenery.

use super::{Document, ObjectId, ObjectKind, gameplay, objects};
use crate::engine::assets::{AssetCatalog, AssetSource, AssetType};
use crate::engine::physics::{BodyMotion, PhysicsDef, ShapeDef};
use crate::engine::props::{PropAssets, rigid_model_bounds};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct Options {
    pub locked: bool,
    pub allow_pickup: bool,
    pub npc_only_movement: bool,
}

pub(in crate::editor) fn defaults(catalog: &AssetCatalog, model: &str) -> Result<Options, String> {
    let profile = placement_profile(catalog, model)?;
    Ok(Options {
        locked: false,
        allow_pickup: profile.pickup,
        npc_only_movement: false,
    })
}

fn placement_profile(catalog: &AssetCatalog, model: &str) -> Result<PhysicsDef, String> {
    let entry = catalog
        .placeable(model)
        .ok_or("Choose a catalog prop first")?;
    if entry.asset_type.as_str() != AssetType::PROP || entry.source != AssetSource::File {
        return Err("A Physics Prop requires a file-backed rigid prop, not an entity".into());
    }
    if !entry.editor_placement_lights.is_empty() {
        return Err("Use ordinary placement for a prop with catalog light sources".into());
    }
    if model == crate::engine::escalator::MODEL
        || model == crate::engine::electrical_panel::MODEL
        || crate::engine::animated_door::preset(model).is_some()
        || crate::game::audio::christmas::music_box_preset(model).is_some()
    {
        return Err("Use ordinary placement for this built-in mechanism".into());
    }
    let profiles = [
        entry.editor_placement_physics.as_ref(),
        entry.physics.as_ref(),
    ];
    if profiles
        .into_iter()
        .flatten()
        .any(|profile| profile.motion != BodyMotion::Dynamic)
    {
        return Err("This catalog model's physics are reserved. Use ordinary placement".into());
    }
    let mut profile = profiles
        .into_iter()
        .flatten()
        .next()
        .cloned()
        .unwrap_or_else(|| PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            ..PhysicsDef::default()
        });
    // An editor preset cannot enable pickup for an explicitly restricted asset.
    profile.pickup = profiles
        .into_iter()
        .flatten()
        .all(|candidate| candidate.pickup);
    Ok(profile)
}

impl Document {
    pub(in crate::editor) fn add_physics_prop(
        &mut self,
        position: [f32; 3],
        model: &str,
        catalog: &AssetCatalog,
        options: Options,
    ) -> Result<ObjectId, String> {
        let mut profile = placement_profile(catalog, model)?;
        if options.allow_pickup && !profile.pickup {
            return Err("This catalog model does not allow pickup".into());
        }
        if options.locked && options.npc_only_movement {
            return Err("Unlock object physics to enable NPC-only movement".into());
        }
        profile.npc_only_movement = options.npc_only_movement;
        let (min, max) = rigid_model_bounds(&mut PropAssets::load_default(), catalog, model)?;
        let (mut raw, id) =
            self.catalog_add_candidate(ObjectKind::Prop, position, Some(model), catalog)?;
        let object = objects::object_mut(&mut raw, id)?;
        if options.locked {
            // A fixed block is never a runtime pickup. Keep its independently
            // saved authoring choice without asking the physics format to allow it.
            drop(object.insert("editor_locked_pickup".into(), json!(options.allow_pickup)));
            // The fixed rigid shape owns loose-prop contacts. The existing
            // solid box is still the player controller's fixed scenery path.
            drop(object.insert("solid".into(), json!(true)));
            profile.motion = BodyMotion::Fixed;
            profile.pickup = false;
            profile.water = None;
            profile.reset_group = None;
            if profile.shape.is_none() {
                #[expect(
                    clippy::arithmetic_side_effects,
                    reason = "decoded rigid model bounds are finite and shape validation bounds the resulting half extents"
                )]
                let half = (glam::Vec3::from_array(max) - glam::Vec3::from_array(min)) * 0.5;
                profile.shape = Some(ShapeDef::Cuboid {
                    half_extents: half.to_array(),
                });
            }
        } else {
            profile.pickup = options.allow_pickup;
            if profile.reset_group.is_none() {
                profile.reset_group = Some(gameplay::unused_physics_group(self.level())?);
            }
        }
        drop(object.insert(
            "physics".into(),
            serde_json::to_value(profile).map_err(|error| error.to_string())?,
        ));
        self.accept_edit(raw)?;
        Ok(id)
    }
}
