//! One bounded previous preview, keyed by each prepared part's dependencies.
use crate::editor::document::value_heap_charge;
use crate::engine::{
    level::LevelDef,
    loader::PropCatalog,
    materials::MaterialTable,
    render::{LevelBuild, PreviewDependencies, PreviewRequest},
};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Reuse {
    previous: Option<Entry>,
    pub(super) inputs: String,
    pub(super) metrics: Value,
}
struct Entry {
    scene: Identity,
    build: BuildOwner,
    dependencies: PreviewDependencies,
}

enum BuildOwner {
    Optional(Arc<LevelBuild>),
    Displayed(std::sync::Weak<LevelBuild>),
}
impl BuildOwner {
    fn get(&self) -> Option<Arc<LevelBuild>> {
        match self {
            Self::Optional(build) => Some(Arc::clone(build)),
            Self::Displayed(build) => build.upgrade(),
        }
    }
}

impl Reuse {
    #[cfg(test)]
    pub(super) fn display_owner_only(&mut self) -> Option<Arc<LevelBuild>> {
        let entry = self.previous.as_mut()?;
        let displayed = entry.build.get()?;
        entry.build = BuildOwner::Displayed(Arc::downgrade(&displayed));
        Some(displayed)
    }

    pub fn build(
        &mut self,
        level: &LevelDef,
        catalog: &PropCatalog,
        assets: &mut crate::engine::props::PropAssets,
        materials: &MaterialTable,
        inputs: &str,
    ) -> Result<(Arc<LevelBuild>, bool, bool), String> {
        crate::engine::resources::checkpoint()?;
        if self.previous.as_ref().is_some_and(|old| {
            old.scene.source.get("id").and_then(Value::as_str) != Some(level.id.as_str())
        }) {
            self.previous = None;
        }
        let scene = identity(level, materials, inputs)?;
        if let Some(old) = &self.previous
            && old.scene == scene
            && let Some(build) = old.build.get()
        {
            self.metrics = json!({"whole_build":true});
            return Ok((build, true, true));
        }
        let previous = self
            .previous
            .as_ref()
            // Avoid pinning an oversized display during an asset replacement.
            .filter(|old| old.scene.inputs == inputs)
            .and_then(|old| old.build.get().map(|build| (build, &old.dependencies)));
        let (prepared, dependencies) = crate::engine::render::build_authoring_preview_reusing(
            level,
            catalog,
            assets,
            materials,
            &PreviewRequest {
                source: &scene.source,
                materials: &scene.materials,
                inputs,
                previous: previous
                    .as_ref()
                    .map(|(build, facts)| (build.as_ref(), *facts)),
            },
        );
        crate::engine::resources::checkpoint()?;
        let dependency_bytes = dependencies
            .reuse_key_bytes(value_heap_charge)
            .saturating_add(value_heap_charge(&scene.source))
            .saturating_add(value_heap_charge(&scene.materials))
            .saturating_add(scene.inputs.capacity());
        crate::engine::resources::checkpoint()?;
        self.metrics = json!({
            "key_bytes":dependency_bytes,"whole_build":false, "reused_prop_batches":dependencies.reused_batches,
            "prop_batches":dependencies.batch_count(), "reused_mesh":dependencies.reused_mesh,
        });
        let build = Arc::new(prepared);
        let reused_props = dependencies.reused_props;
        // One previous identity, with weak reuse for oversized displayed builds.
        // A cancelled undisplayed result expires without retaining its geometry.
        let optional_limit = usize::try_from(crate::engine::resources::cpu_budget() / 4)
            .unwrap_or(usize::MAX)
            .min(512 * 1024 * 1024);
        self.previous = (dependency_bytes <= optional_limit).then(|| Entry {
            scene,
            build: if build.retained_bytes().saturating_add(dependency_bytes) <= optional_limit {
                BuildOwner::Optional(Arc::clone(&build))
            } else {
                BuildOwner::Displayed(Arc::downgrade(&build))
            },
            dependencies,
        });
        Ok((build, false, reused_props))
    }
}

#[derive(PartialEq)]
struct Identity {
    source: Value,
    materials: Value,
    inputs: String,
}

fn identity(level: &LevelDef, materials: &MaterialTable, inputs: &str) -> Result<Identity, String> {
    let mut source = serde_json::to_value(level).map_err(|error| error.to_string())?;
    super::lighting::strip_photometry(&mut source);
    // Installation/character creation consume these fields; static geometry,
    // prop instancing and fixture placement do not. Unknown fields stay
    // in the key, conservatively invalidating reuse.
    if let Some(fields) = source.as_object_mut() {
        for field in [
            "name",
            "author",
            "description",
            "crosshair",
            "requires_full_lighting",
            "transitions",
            "scripts",
            "script_sources",
            "environment",
            "sky",
            "global_illuminators",
            "weather",
            "weather_alternate",
            "weather_cycle",
            "fog_regions",
            "ground_fog",
            "sound_emitters",
        ] {
            drop(fields.remove(field));
        }
    }
    let material_key: Vec<_> = materials
        .entries()
        .iter()
        .map(|entry| {
            let mut identity = entry.clone();
            identity.image = None;
            format!("{identity:?}")
        })
        .collect();
    let texture_keys: Vec<_> = materials
        .textures()
        .iter()
        .map(|texture| &texture.key)
        .collect();
    Ok(Identity {
        source,
        materials: json!({"materials":material_key,"textures":texture_keys}),
        inputs: inputs.to_owned(),
    })
}
