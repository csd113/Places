//! Versioned, map-local catalog closure shared by the compiler and player.
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::assets::{AssetCatalog, MAX_CATALOG_JSON_BYTES};
use crate::engine::level::LevelDef;

/// Provenance is shared by runtime admission, verification and build reuse.
/// The complete tool and catalog digests describe the original build, while
/// only the preparation code and referenced definitions determine reuse.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuildInputs {
    pub revision: u32,
    pub source_sha256: String,
    pub catalog_sha256: String,
    pub catalog_inputs: CatalogInputs,
    pub compiler_code_sha256: String,
    pub tool_sha256: String,
    pub compact: bool,
}

impl BuildInputs {
    pub(crate) const REVISION: u32 = 2;
    pub(crate) const ENTRY: &str = "build-inputs.json";

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, String> {
        let inputs: Self = serde_json::from_slice(bytes)
            .map_err(|error| format!("Invalid compiler input provenance: {error}"))?;
        if inputs.revision != Self::REVISION || inputs.catalog_inputs.revision != 1 {
            return Err(
                "Unsupported compiler input provenance. Rebuild with Places Editor.".into(),
            );
        }
        for (name, hash) in [
            ("source", &inputs.source_sha256),
            ("catalog", &inputs.catalog_sha256),
            ("preparation code", &inputs.compiler_code_sha256),
            ("tool", &inputs.tool_sha256),
        ] {
            super::manifest::validate_sha256("compiler input", name, hash)?;
        }
        Ok(inputs)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogInputs {
    pub revision: u32,
    pub entries: BTreeMap<String, Option<Value>>,
}

impl CatalogInputs {
    /// Includes absent lookups, fixture models, and recursive material/image
    /// references. Adding a formerly missing asset therefore invalidates it.
    /// # Errors
    /// Rejects malformed catalog JSON or missing asset collection.
    pub fn for_level(level: &LevelDef, bytes: &[u8]) -> Result<Self, String> {
        let catalog = AssetCatalog::from_json_str(catalog_text(bytes)?)?;
        Self::for_validated_catalog(level, bytes, &catalog)
    }

    /// Compute the closure from the raw records paired with their validated parser output.
    pub(crate) fn for_validated_catalog(
        level: &LevelDef,
        bytes: &[u8],
        catalog: &AssetCatalog,
    ) -> Result<Self, String> {
        let index = CatalogIndex::parse(bytes)?;
        Ok(Self::for_validated_catalog_indexed(level, &index, catalog))
    }

    pub(crate) fn for_validated_catalog_indexed(
        level: &LevelDef,
        index: &CatalogIndex,
        catalog: &AssetCatalog,
    ) -> Self {
        index.collect(level, catalog)
    }

    /// Return the exact typed catalog used to check this installation. Runtime
    /// placement and materials can then share it without another file lookup.
    pub(super) fn verified_catalog(
        &self,
        level: &LevelDef,
        bytes: &[u8],
    ) -> Result<Option<AssetCatalog>, String> {
        let catalog = AssetCatalog::from_json_str(catalog_text(bytes)?)?;
        Ok((Self::for_validated_catalog(level, bytes, &catalog)? == *self).then_some(catalog))
    }

    fn collect_pending<'a>(
        level: &LevelDef,
        catalog: &AssetCatalog,
        lookup: impl Fn(&str) -> Option<&'a Value>,
    ) -> Self {
        let mut pending: BTreeSet<String> =
            crate::engine::materials::referenced_material_ids(level)
                .into_iter()
                .collect();
        pending.extend(level.decals.iter().map(|decal| decal.material.clone()));
        pending.extend(level.props.iter().map(|prop| prop.model.clone()));
        pending.extend(
            level
                .props
                .iter()
                .filter_map(|prop| prop.character_texture.clone())
                .chain(
                    level
                        .spawn_templates
                        .iter()
                        .filter_map(|template| template.character_texture.clone()),
                ),
        );
        pending.extend(
            level
                .spawn_templates
                .iter()
                .map(|template| template.model.clone()),
        );
        for light in &level.ceiling_lights {
            let _added = pending.insert(light.fixture.clone());
            if let Some(model) = crate::engine::lighting::fixture_model_id(&light.fixture) {
                let _model_added = pending.insert(model.into());
            }
        }
        pending.extend(level.sky_background_texture().map(str::to_owned));
        if !level.elevators.is_empty() {
            pending.extend(crate::engine::elevator::MODEL_IDS.map(str::to_owned));
        }
        add_mechanism_entries(level, &mut pending);
        pending.extend(
            level
                .global_illuminators
                .iter()
                .filter_map(crate::engine::level::GlobalIlluminatorDef::visual_texture)
                .map(str::to_owned),
        );
        let mut entries = BTreeMap::new();
        while let Some(id) = pending.pop_first() {
            if entries.contains_key(&id) {
                continue;
            }
            let record = lookup(id.as_str());
            if let Some(definition) = catalog.get(&id) {
                pending.extend(
                    [
                        &definition.texture,
                        &definition.normal_texture,
                        &definition.emissive_mask,
                        &definition.uv_response_mask,
                        &definition.baseboard,
                    ]
                    .into_iter()
                    .flatten()
                    .cloned(),
                );
            }
            drop(entries.insert(id, record.cloned()));
        }
        Self {
            revision: 1,
            entries,
        }
    }

    /// # Errors
    /// Rejects unsupported closure versions or serialization errors.
    pub fn identity(&self) -> Result<String, String> {
        if self.revision != 1 {
            return Err("Unsupported catalog closure revision; rebuild package".into());
        }
        Ok(super::hash::sha256_hex(
            &crate::engine::canonical_json::canonical_json_bytes(self)?,
        ))
    }
}

pub(crate) struct CatalogIndex {
    assets: Vec<Value>,
    index: BTreeMap<String, usize>,
}

impl CatalogIndex {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, String> {
        let mut value: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        let stored = value
            .get_mut("assets")
            .and_then(Value::as_array_mut)
            .ok_or("Catalog has no assets array")?;
        let assets = std::mem::take(stored);
        let mut index = BTreeMap::new();
        for (position, entry) in assets.iter().enumerate() {
            if let Some(id) = entry.get("id").and_then(Value::as_str) {
                let _replaced = index.insert(id.trim().to_owned(), position);
            }
        }
        Ok(Self { assets, index })
    }

    fn collect(&self, level: &LevelDef, catalog: &AssetCatalog) -> CatalogInputs {
        CatalogInputs::collect_pending(level, catalog, |id| {
            self.index
                .get(id)
                .and_then(|position| self.assets.get(*position))
        })
    }
}

fn add_mechanism_entries(level: &LevelDef, pending: &mut BTreeSet<String>) {
    use crate::engine::{electrical_panel, level::zombie_horde, props::extractor_hood};
    if electrical_panel::present(level) {
        pending.extend(electrical_panel::INTERNAL_MODELS.map(|(id, _)| id.to_owned()));
    }
    if extractor_hood::present(level) {
        let _added = pending.insert(extractor_hood::DUCT_ID.into());
    }
    if zombie_horde::has_boards(level) {
        let _added = pending.insert(zombie_horde::BOARD_MODEL.into());
    }
    if zombie_horde::enabled(level) {
        pending
            .extend([zombie_horde::ZOMBIE_MODEL, zombie_horde::ZOMBIE_TEXTURE].map(str::to_owned));
        if zombie_horde::robot_rewards(level) {
            let _added = pending.insert(zombie_horde::ROBOT_TEXTURE.into());
        }
    }
}

fn catalog_text(bytes: &[u8]) -> Result<&str, String> {
    if bytes.len() > MAX_CATALOG_JSON_BYTES {
        return Err("Catalog exceeds input limit".into());
    }
    std::str::from_utf8(bytes).map_err(|error| error.to_string())
}
