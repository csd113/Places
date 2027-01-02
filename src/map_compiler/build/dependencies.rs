//! Resolve material, model, appearance and runtime dependencies from the captured assets.

use crate::engine::level::LevelDef;
use crate::engine::materials::{MaterialTable, TextureCache};
use crate::engine::package::collision::CompiledCollision;
use crate::engine::package::manifest::{DependencyKind, PackageDependency};
use crate::map_compiler::asset_inputs::AssetInputs;
use crate::map_compiler::progress;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Keep the measured level-owned variants until the navigation gate. A
/// non-Hunt job does not allocate a form registry or resolve extra materials.
pub(in crate::map_compiler) fn resolve_hunt(
    level: &LevelDef,
    assets: &AssetInputs,
    models: &mut crate::engine::props::PropAssets,
    textures: &mut TextureCache,
) -> Result<Option<std::sync::Arc<crate::engine::prop_hunt::Forms>>, String> {
    if !crate::engine::game_mode::prop_hunt_enabled(level) {
        return Ok(None);
    }
    let characters =
        crate::engine::render::CharacterScene::spawn_characters(level, assets.catalog(), models);
    crate::engine::game_mode::validate_hunt_seats(level, characters.characters().len())?;
    let materials = resolve_build_materials(level, assets.catalog(), assets.root(), textures)?;
    crate::engine::prop_hunt::Forms::load(level, assets.catalog(), models, &materials)
}

pub(super) fn resolve_build_materials(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    asset_root: &Path,
    textures: &mut TextureCache,
) -> Result<MaterialTable, String> {
    let materials = crate::engine::materials::resolve_materials(
        level,
        catalog.assets(),
        None,
        Some(asset_root),
        textures,
    )?;
    crate::engine::materials::check_texture_budget(&materials)
        .map_err(|error| format!("level `{}`: {error}", level.id))?;
    Ok(materials)
}

fn character_texture_ids(level: &LevelDef) -> impl Iterator<Item = &str> {
    level
        .props
        .iter()
        .filter_map(|prop| prop.character_texture.as_deref())
        .chain(
            level
                .spawn_templates
                .iter()
                .filter_map(|template| template.character_texture.as_deref()),
        )
}

fn celestial_texture_ids(level: &LevelDef) -> impl Iterator<Item = &'static str> + '_ {
    level
        .global_illuminators
        .iter()
        .filter_map(crate::engine::level::GlobalIlluminatorDef::visual_texture)
}

fn validate_appearance_textures(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    asset_root: &Path,
    assets: &mut crate::engine::props::PropAssets,
) -> Result<(), String> {
    for id in character_texture_ids(level) {
        progress::check_cancelled()?;
        let _validated_image = assets.character_texture(catalog.assets(), id)?;
    }
    for id in celestial_texture_ids(level) {
        progress::check_cancelled()?;
        let path = catalog
            .assets()
            .texture_path(id)
            .ok_or_else(|| format!("Missing celestial texture '{id}'"))?;
        let _validated_image = crate::engine::materials::load_celestial_relative(asset_root, path)?;
    }
    Ok(())
}

/// Models and fitted appearances common to editable previews and compilation.
/// Runtime-only requirements (including player tools, audio and Horde checks)
/// stay in the compiler. Missing preview assets may use engine placeholders.
pub struct SceneAssets<'a> {
    pub(crate) models: BTreeSet<String>,
    pub(crate) appearances: BTreeSet<&'a str>,
}

pub fn scene_assets<'a>(
    level: &'a LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
) -> SceneAssets<'a> {
    // Spawn actions can choose any template, including an override. A model
    // dependency covers its embedded images and geometry, with separate paths
    // for motion supplements and generated parts.
    let mut models: BTreeSet<_> = level
        .props
        .iter()
        .map(|prop| prop.model.as_str())
        .chain(
            level
                .spawn_templates
                .iter()
                .map(|template| template.model.as_str()),
        )
        .chain(
            level
                .ceiling_lights
                .iter()
                .filter_map(|light| crate::engine::lighting::fixture_model_id(&light.fixture)),
        )
        .filter_map(|id| catalog.get(id).model)
        .collect();
    models.extend(companion_models(level, catalog).map(str::to_owned));
    if crate::engine::electrical_panel::present(level) {
        models.extend(crate::engine::electrical_panel::asset_paths().map(str::to_owned));
    }
    if !level.elevators.is_empty() {
        models.extend(
            crate::engine::elevator::MODEL_IDS
                .into_iter()
                .filter_map(|id| {
                    catalog
                        .assets()
                        .get(id)
                        .and_then(|entry| entry.model.clone())
                }),
        );
    }
    SceneAssets {
        models,
        appearances: character_texture_ids(level).collect(),
    }
}

fn companion_models<'a>(
    level: &'a LevelDef,
    catalog: &'a crate::engine::loader::PropCatalog,
) -> impl Iterator<Item = &'static str> + 'a {
    let costumes = level
        .props
        .iter()
        .any(|prop| prop.feltling_costume.is_some())
        .then_some(crate::engine::props::feltling_costume::PARTS)
        .into_iter()
        .flatten()
        .map(|(_, path)| path);
    let motions = level
        .props
        .iter()
        .map(|prop| prop.model.as_str())
        .chain(
            level
                .spawn_templates
                .iter()
                .map(|template| template.model.as_str()),
        )
        .filter_map(|id| catalog.get(id).model)
        .flat_map(|model| crate::engine::props::motion_dependencies(&model));
    crate::engine::physics::prop_fracture::dependency_paths(level)
        .chain(costumes)
        .chain(motions)
        .chain(
            crate::engine::props::extractor_hood::present(level)
                .then_some(crate::engine::props::extractor_hood::DUCT_PATH),
        )
}

pub(in crate::map_compiler) fn collect_dependencies(
    level: &LevelDef,
    assets: &AssetInputs,
    warnings: &mut Vec<String>,
) -> Result<Vec<PackageDependency>, String> {
    let catalog = assets.catalog();
    let mut identities = BTreeMap::new();
    let mut add = |kind: DependencyKind, path: &str| -> Result<(), String> {
        progress::check_cancelled()?;
        let key = (dependency_kind_name(kind), path.to_owned());
        if let std::collections::btree_map::Entry::Vacant(entry) = identities.entry(key) {
            let _inserted = entry.insert(assets.dependency(kind, path, warnings)?);
        }
        Ok(())
    };

    let scene = scene_assets(level, catalog);
    for path in scene.models {
        add(DependencyKind::Model, &path)?;
    }
    collect_fixed_runtime_dependencies(level, catalog, assets.root(), &mut add)?;
    let mut add_appearance = |id: &str| {
        let path = catalog
            .assets()
            .texture_path(id)
            .ok_or_else(|| format!("Missing appearance texture '{id}'"))?;
        add(DependencyKind::Texture, path)
    };
    scene
        .appearances
        .into_iter()
        .try_for_each(&mut add_appearance)?;
    celestial_texture_ids(level).try_for_each(add_appearance)?;
    let mut material_ids = crate::engine::materials::referenced_material_ids(level);
    material_ids.sort();
    material_ids.dedup();
    for id in material_ids {
        // Runtime materials consume albedo, normal and emission-mask images.
        // Changing any of their bytes must invalidate the shared prepared stage.
        let material = catalog.assets().material(&id);
        for texture in [
            catalog.assets().material_texture(&id),
            material.and_then(|entry| entry.normal_texture.as_deref()),
            material.and_then(|entry| entry.emissive_mask.as_deref()),
            material.and_then(|entry| entry.uv_response_mask.as_deref()),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(path) = catalog.assets().texture_path(texture) {
                add(DependencyKind::Texture, path)?;
            }
        }
    }
    for light in &level.ceiling_lights {
        if let Some(path) = catalog.assets().fixture_sheet_path(&light.fixture) {
            add(DependencyKind::Texture, path)?;
        }
    }
    for decal in &level.decals {
        if let Some(entry) = catalog.assets().get(&decal.material)
            && entry.asset_type.as_str() == crate::engine::assets::AssetType::DECAL
            && let Some(path) = entry.model.as_deref()
        {
            add(DependencyKind::Texture, path)?;
        }
    }
    // The sky sheet is a level dependency like any surface texture: editing it
    // must invalidate the prepared package.
    if let Some(path) = level
        .sky_background_texture()
        .and_then(|id| catalog.assets().texture_path(id))
    {
        add(DependencyKind::Texture, path)?;
    }
    if !level.water.is_empty() {
        add(
            DependencyKind::Texture,
            crate::engine::assets::CAUSTICS_MASK_PATH,
        )?;
    }
    let dependencies: Vec<_> = identities.into_values().flatten().collect();
    crate::engine::package::dependencies::validate_audio(level, &dependencies)?;
    crate::engine::level::zombie_horde::validate_zombie_dependencies(level, &dependencies)?;
    Ok(dependencies)
}

fn validate_hood_assets(
    assets: &AssetInputs,
    models: &mut crate::engine::props::PropAssets,
) -> Result<(), String> {
    use crate::engine::props::extractor_hood as hood;
    let catalog = assets.catalog().assets();
    for (id, path, placeable) in [
        (hood::MODEL, hood::BODY_PATH, true),
        (hood::DUCT_ID, hood::DUCT_PATH, false),
    ] {
        if catalog.get(id).is_none_or(|entry| {
            entry.model.as_deref() != Some(path) || entry.is_placeable() != placeable
        }) {
            return Err(format!(
                "Extractor hood stock '{id}' needs its catalog entry for '{path}'"
            ));
        }
    }
    hood::validate_models(models)
}

fn collect_fixed_runtime_dependencies(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    root: &std::path::Path,
    add: &mut impl FnMut(DependencyKind, &str) -> Result<(), String>,
) -> Result<(), String> {
    use crate::engine::{entities::npc_pistol, level::zombie_horde, rules::pistol};
    let audio = crate::engine::audio::LevelAudio::from(level);
    audio.validate(root)?;
    for path in audio.paths() {
        add(DependencyKind::Audio, path)?;
    }
    if zombie_horde::enabled(level) {
        for (kind, path) in zombie_horde::zombie_dependencies(level) {
            add(kind, path)?;
        }
        add(DependencyKind::Model, zombie_horde::CLAMBER_MOTION)?;
        if root.join(pistol::NPC_MOTION).is_file() {
            add(DependencyKind::Model, pistol::NPC_MOTION)?;
        }
    }
    if zombie_horde::has_boards(level) {
        add(DependencyKind::Model, zombie_horde::BOARD_MODEL_PATH)?;
    }
    for id in level
        .elevators
        .first()
        .into_iter()
        .flat_map(|_| crate::engine::elevator::MODEL_IDS)
    {
        let path = catalog
            .assets()
            .get(id)
            .and_then(|entry| entry.model.as_deref())
            .ok_or_else(|| format!("Missing elevator model {id}"))?;
        add(DependencyKind::Model, path)?;
    }
    if !npc_pistol::required(level) {
        return Ok(());
    }
    for path in pistol_parts(level) {
        add(DependencyKind::Model, path)?;
    }
    if npc_pistol::used(level) {
        add(DependencyKind::Model, pistol::NPC_MOTION)?;
    }
    add(DependencyKind::Texture, pistol::IMPACT_TEXTURE)
}

fn pistol_parts(level: &LevelDef) -> impl Iterator<Item = &'static str> {
    use crate::engine::{entities::npc_pistol, rules::pistol};
    let player_models = level
        .tools
        .pistol
        .then_some(pistol::PLAYER_MODELS)
        .into_iter()
        .flatten();
    let npc_models = npc_pistol::used(level).then_some(pistol::NPC_MODEL);
    std::iter::once(pistol::CASING_MODEL)
        .chain(player_models)
        .chain(npc_models)
}

/// Resolve live assets only after their complete identity set is captured.
/// Validation and geometry share successful decodes from the same job.
pub(super) fn validate_runtime_assets(
    level: &LevelDef,
    inputs: &AssetInputs,
    assets: &mut crate::engine::props::PropAssets,
) -> Result<(), String> {
    use crate::engine::{entities::npc_pistol, level::zombie_horde, rules::pistol};
    let catalog = inputs.catalog();
    let root = inputs.root();
    validate_appearance_textures(level, catalog, root, assets)?;
    if crate::engine::props::extractor_hood::present(level) {
        validate_hood_assets(inputs, assets)?;
    }
    if crate::engine::electrical_panel::present(level) {
        for path in crate::engine::electrical_panel::asset_paths() {
            progress::check_cancelled()?;
            let part = assets
                .resolve(path)
                .map_err(|error| format!("Electrical panel part '{path}': {error}"))?;
            if part.model.is_animatable() || part.model.bounds().is_none() {
                return Err(format!("Electrical panel part '{path}' needs a fixed mesh"));
            }
        }
    }
    if zombie_horde::enabled(level) {
        zombie_horde::validate_zombie_assets(level, catalog.assets(), assets)?;
    }
    if zombie_horde::has_boards(level) {
        zombie_horde::validate_board_mounts(
            level,
            &CompiledCollision::from_level(level),
            catalog.assets(),
            assets,
        )?;
    }
    if !npc_pistol::required(level) {
        return Ok(());
    }
    for path in pistol_parts(level) {
        progress::check_cancelled()?;
        let model = assets.resolve(path)?;
        if model.model.bounds().is_none() || model.model.is_animatable() {
            return Err(format!(
                "Starter pistol part {path} requires a rigid drawable mesh"
            ));
        }
    }
    if npc_pistol::used(level) {
        let model = assets.resolve("entities/mannequin/model/mannequin.glb")?;
        if !["pistol_idle", "pistol_walk"].into_iter().all(|clip| {
            model
                .model
                .animations
                .iter()
                .any(|animation| animation.name == clip)
        }) {
            return Err(
                "Mannequin pistol animation supplement is missing its idle or walk clip".into(),
            );
        }
    }
    let image = crate::engine::materials::load_image_relative(root, pistol::IMPACT_TEXTURE)?;
    if image.width != 128
        || image.height != 128
        || !image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|[_, _, _, alpha]| *alpha == 0)
    {
        return Err(
            "Starter pistol impact sheet needs 128 × 128 pixels with a transparent background"
                .into(),
        );
    }
    Ok(())
}

pub(in crate::map_compiler) const fn dependency_kind_name(kind: DependencyKind) -> &'static str {
    match kind {
        DependencyKind::Model => "model",
        DependencyKind::Texture => "texture",
        DependencyKind::Audio => "audio",
        DependencyKind::Embedded => "embedded",
    }
}
