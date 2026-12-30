//! Installed Prop Hunt forms. A network id is an index into the one verified
//! level, never a model path, a file request, or an arbitrary pose.

mod clearance;
mod eligibility;
mod routes;
mod sight;
pub(crate) use clearance::Hull;
pub(crate) use eligibility::{Shape, measure, model_path};
pub(crate) use sight::Ray;

use super::game_mode;
use crate::engine::collision::WallAabb;
use crate::engine::level::{LevelDef, LevelSurfaces, PropDef};
use crate::engine::loader::PropCatalog;
use crate::engine::materials::MaterialTable;
use crate::engine::props::{LoadedPropAsset, PropAssets};
use crate::engine::render::{PropDraw, plan_prop_draws};
use crate::engine::spatial::{Aabb, CellGrid, CellKey};
use glam::{Quat, Vec3};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// A single admitted, immutable placement. Cloning the model handle preserves
/// the static draw's material variant and all decoded image identities.
#[derive(Debug)]
pub(crate) struct Form {
    pub(crate) model: String,
    pub(crate) asset: Arc<LoadedPropAsset>,
    pub(crate) orientation: Quat,
    pub(crate) scale: f32,
    pub(crate) occludes: bool,
    pub(crate) shape: Shape,
    pub(crate) origin: Vec3,
    pub(crate) own_boxes: Vec<WallAabb>,
}

impl Form {
    pub(crate) fn at_feet(&self, feet: Vec3) -> Vec3 {
        let anchor = self.shape.anchor;
        Vec3::new(feet.x - anchor.x, feet.y - anchor.y, feet.z - anchor.z)
    }

    pub(crate) fn bounds(&self, origin: Vec3) -> Aabb {
        let anchor = self.shape.anchor;
        let size = self.shape.dimensions;
        let x = origin.x + anchor.x;
        let y = origin.y + anchor.y;
        let z = origin.z + anchor.z;
        Aabb {
            min: [size.x.mul_add(-0.5, x), y, size.z.mul_add(-0.5, z)],
            max: [size.x.mul_add(0.5, x), y + size.y, size.z.mul_add(0.5, z)],
        }
    }
}

/// Only Prop Hunt maps allocate these records. Non-solid visible placements
/// can still obstruct a disguise or a sight line, even without a player box.
#[derive(Debug, Default)]
pub(crate) struct Forms {
    entries: BTreeMap<u32, Form>,
    nearby: HashMap<CellKey, Vec<(u32, Aabb)>>,
    large: Vec<(u32, Aabb)>,
}

impl Forms {
    pub(crate) fn get(&self, index: u32) -> Option<&Form> {
        self.entries.get(&index)
    }

    /// One copy per obstacle. Ray length and movement probes are at most
    /// four metres. Larger obstacles go in a separate list, so a giant
    /// landscape mesh cannot cause unbounded cell insertion.
    fn insert_obstacle(&mut self, index: u32, bounds: Aabb) {
        let [x0, _, z0] = bounds.min;
        let [x1, _, z1] = bounds.max;
        if (x1 - x0).max(z1 - z0) > 8.0 {
            self.large.push((index, bounds));
            return;
        }
        let cell = CellGrid::uniform(8.0).cell_of(bounds.centre());
        self.nearby.entry(cell).or_default().push((index, bounds));
    }

    pub(crate) fn nearby(&self, spot: Vec3) -> impl Iterator<Item = (u32, Aabb)> {
        let cell = CellGrid::uniform(8.0).cell_of(spot.to_array());
        let cells = (cell.z.saturating_sub(1)..=cell.z.saturating_add(1)).flat_map(move |z| {
            (cell.x.saturating_sub(1)..=cell.x.saturating_add(1)).map(move |x| CellKey { x, z })
        });
        cells
            .filter_map(|key| self.nearby.get(&key))
            .flatten()
            .chain(&self.large)
            .copied()
    }

    /// Reuse static draw admission, including material slots, vertex and
    /// variant budgets. A placeholder or invisible placement cannot count.
    pub(crate) fn load(
        level: &LevelDef,
        catalog: &PropCatalog,
        assets: &mut PropAssets,
        materials: &MaterialTable,
    ) -> Result<Option<Arc<Self>>, String> {
        let Some((rules, _)) = game_mode::prop_hunt(level) else {
            return Ok(None);
        };
        let mut missing: BTreeMap<&str, String> = rules
            .models
            .iter()
            .map(|id| {
                (
                    id.as_str(),
                    "place an eligible instance on this map".to_string(),
                )
            })
            .collect();
        let allowed: std::collections::BTreeSet<_> = missing.keys().copied().collect();
        let surfaces = LevelSurfaces::new(level);
        let draws = plan_prop_draws(level, catalog, assets, &surfaces, materials);
        let mut result = Self::default();
        let mut variants = HashMap::new();
        for (i, (prop, draw)) in level.props.iter().zip(draws.placements).enumerate() {
            crate::engine::resources::checkpoint()?;
            let index = u32::try_from(i)
                .map_err(|error| format!("Too many Prop Hunt placements ({error})"))?;
            if let PropDraw::Mesh(mesh) = &draw
                && !prop.solid
            {
                result.insert_obstacle(index, mesh.body.bounds);
            }
            if !allowed.contains(prop.model.as_str()) {
                continue;
            }
            match admit(prop, draw, catalog, &surfaces, &mut variants) {
                Ok(form) => {
                    if prop.solid {
                        result.insert_obstacle(index, form.bounds(form.origin));
                    }
                    drop(missing.remove(prop.model.as_str()));
                    drop(result.entries.insert(index, form));
                }
                Err(reason) => {
                    if let Some(message) = missing.get_mut(prop.model.as_str()) {
                        *message = format!("placement {} — {reason}", i.saturating_add(1));
                    }
                }
            }
        }
        if let Some((id, reason)) = missing.first_key_value() {
            return Err(format!("Prop Hunt cannot use `{id}`: {reason}"));
        }
        if result.entries.is_empty() {
            return Err("Prop Hunt needs a visible, eligible disguise on this map".into());
        }
        Ok(Some(Arc::new(result)))
    }
}

type Variants = HashMap<String, Arc<LoadedPropAsset>>;

fn admit(
    prop: &PropDef,
    draw: PropDraw,
    catalog: &PropCatalog,
    surfaces: &LevelSurfaces<'_>,
    variants: &mut Variants,
) -> Result<Form, String> {
    let _path = model_path(catalog.assets(), prop)?;
    let PropDraw::Mesh(mesh) = draw else {
        return Err("The renderer hides this placement or substitutes a placeholder".into());
    };
    if mesh.duct.is_some() {
        return Err("A multi-part fitted structure cannot be copied".into());
    }
    let shape = measure(prop, &mesh.body.asset)?;
    let mut own_boxes = Vec::new();
    prop.push_solid_colliders(surfaces, &mut own_boxes);
    Ok(Form {
        model: prop.model.clone(),
        asset: with_emission(prop, mesh.body.asset, variants)?,
        orientation: prop.orientation(),
        scale: prop.scale,
        occludes: prop.occludes,
        shape,
        origin: mesh.body.transform.w_axis.truncate(),
        own_boxes,
    })
}

/// Static batches carry per-slot emission beside their mesh. Dynamic objects
/// share per-mesh slots, so differing appearances need distinct cache keys.
fn with_emission(
    prop: &PropDef,
    asset: Arc<LoadedPropAsset>,
    variants: &mut Variants,
) -> Result<Arc<LoadedPropAsset>, String> {
    if prop.emission_overrides.is_empty() {
        return Ok(asset);
    }
    let mut bytes = Vec::new();
    for (slot, value) in &prop.emission_overrides {
        bytes.extend_from_slice(&slot.to_le_bytes());
        for component in value.color.into_iter().chain([value.intensity]) {
            bytes.extend_from_slice(&component.to_le_bytes());
        }
    }
    let id = format!(
        "{}#emission-{}",
        asset.model_path,
        crate::engine::package::hash::sha256_hex(&bytes)
    );
    if let Some(existing) = variants.get(&id) {
        return Ok(Arc::clone(existing));
    }
    if variants.len() >= crate::engine::level::MAX_LEVEL_PROP_MODELS {
        return Err("The map has too many distinct emission variants".into());
    }
    let mut model = asset.model.clone();
    for part in &mut model.submeshes {
        if let Some(value) = prop.emission_overrides.get(&part.material) {
            part.emission.color = value.color;
            part.emission.intensity = value.intensity;
        }
    }
    let resolved = Arc::new(LoadedPropAsset {
        model_path: id.clone(),
        model,
    });
    drop(variants.insert(id, Arc::clone(&resolved)));
    Ok(resolved)
}
