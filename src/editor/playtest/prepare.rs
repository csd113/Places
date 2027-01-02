//! Private Test Map preparation builds an in-memory world without saving
//! sources or publishing a package. The compiler still validates final builds.
use crate::engine::{
    assets::AssetCatalog, level::LevelDef, loader::LoadedLevel, props::PropAssets,
};
use crate::engine::{nav::NavMesh, package::collision::CompiledCollision, resources};
use crate::game::CollisionWorld;
use sha2::{Digest as _, Sha256};

/// Only Test Map snapshots qualify. An edit preview can move or hide props.
/// The player, dynamic actors, controls, physics and scripts always start fresh.
#[derive(Default)]
pub(in crate::editor) struct TestCache(Option<Previous>);

struct Previous {
    member: String,
    key: [u8; 32],
    collision: CompiledCollision,
    navigation: NavMesh,
    warning: String,
}

impl TestCache {
    pub fn retain_for(&mut self, member: &str) {
        if self
            .0
            .as_ref()
            .is_some_and(|old| old.member != member || resources::optional_scratch(0).is_none())
        {
            self.0 = None;
        }
    }

    fn prepare(
        &mut self,
        level: &LevelDef,
    ) -> Result<(CompiledCollision, NavMesh, String), String> {
        let mut stages = crate::engine::perf::loading::StageTimer::new("editor-test");
        // Hash the entire validated, prepared test source, including script
        // snapshots, door definitions, templates and ordered actor inputs.
        let fingerprint = test_key(level);
        resources::checkpoint()?;
        if let Some(old) = &self.0
            && Some(old.key) == fingerprint
        {
            let inputs = (
                old.collision.clone(),
                old.navigation.clone(),
                old.warning.clone(),
            );
            stages.step("physical-hit");
            return Ok(inputs);
        }
        self.0 = None;
        let collision = CompiledCollision::from_level(level);
        resources::checkpoint()?;
        stages.step("collision");
        let mut warnings = Vec::new();
        let (navigation, _report) =
            crate::map_compiler::prepare_navigation(level, &collision, 1, &mut warnings)?;
        resources::checkpoint()?;
        let warning = warnings.into_iter().take(4).collect::<Vec<_>>().join(" ");
        let bytes = navigation
            .retained_heap_bytes()
            .saturating_add(collision.retained_heap_bytes())
            .saturating_add(warning.len())
            .saturating_add(level.id.len());
        if let Some(key) = fingerprint
            && bytes <= 16 * 1024 * 1024
            && let Some(_charge) = resources::optional_scratch(bytes)
        {
            self.0 = Some(Previous {
                member: level.id.clone(),
                key,
                collision: collision.clone(),
                navigation: navigation.clone(),
                warning: warning.clone(),
            });
        }
        stages.step("navigation");
        Ok((collision, navigation, warning))
    }
}

fn test_key(level: &LevelDef) -> Option<[u8; 32]> {
    // Stream into the digest instead of retaining another source document.
    struct Key(Sha256);
    impl std::io::Write for Key {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut key = Key(Sha256::new());
    serde_json::to_writer(&mut key, level).ok()?;
    Some(key.0.finalize().into())
}

pub(in crate::editor) struct PreparedTest {
    pub world: CollisionWorld,
    pub physics: crate::editor::playtest::session::PreparedPhysics,
    pub audio: crate::game::session::audio::WorldAudio,
    pub acoustics: crate::engine::audio::acoustics::AcousticScene,
    pub warning: String,
}

/// Validate the same authored schema, built-in references and bounded modules
/// used for final source admission, without asking for final lighting output.
pub(in crate::editor) fn validate(level: &LevelDef, catalog: &AssetCatalog) -> Result<(), String> {
    crate::engine::resources::checkpoint()?;
    crate::engine::loader::validate_level(level)?;
    crate::engine::level::zombie_horde::validate_playable(level)?;
    crate::engine::resources::checkpoint()?;
    crate::engine::project::validate_level_assets(level, catalog)?;
    crate::engine::resources::checkpoint()?;
    crate::engine::scripting::check_level(level)?;
    crate::engine::resources::checkpoint()
}

impl PreparedTest {
    pub fn prepare(
        loaded: &LoadedLevel,
        assets: &mut PropAssets,
        cache: &mut TestCache,
    ) -> Result<Self, String> {
        crate::engine::progress::stage("Preparing gameplay navigation");
        crate::engine::resources::checkpoint()?;
        if let Some(issue) = crate::engine::structure::clearances(&loaded.level).first() {
            return Err(format!(
                "Structural clearance: room {} ceiling and room {} floor leave {:.3} m; need {:.2} m. Review Safety before testing.",
                issue.lower,
                issue.upper,
                issue.gap,
                crate::engine::level::MIN_STRUCTURE_M,
            ));
        }
        let (collision, navigation, warning) = cache.prepare(&loaded.level)?;
        crate::engine::resources::checkpoint()?;
        if let Some(forms) = &loaded.prop_hunt {
            forms.validate_routes(&loaded.level, &collision, &navigation)?;
        }
        let actors =
            crate::engine::entities::PosedActors::prepare(&loaded.level, &loaded.catalog, assets)?;
        let world = CollisionWorld::from_compiled_playable(loaded, collision, navigation, actors)?
            .with_ground_materials(&loaded.level, &loaded.materials);
        crate::engine::resources::checkpoint()?;
        crate::engine::progress::stage("Preparing gameplay physics");
        if crate::engine::level::zombie_horde::enabled(&loaded.level) {
            crate::engine::level::zombie_horde::validate_zombie_assets(
                &loaded.level,
                loaded.catalog.assets(),
                assets,
            )?;
        }
        crate::engine::resources::checkpoint()?;
        let physics =
            crate::editor::playtest::session::PreparedPhysics::prepare(loaded, &world, assets)?;
        crate::engine::resources::checkpoint()?;
        crate::engine::progress::stage("Preparing gameplay audio");
        let mut audio = crate::game::session::audio::WorldAudio::default();
        audio.prepare(&loaded.level, &loaded.catalog, &[]);
        crate::engine::resources::checkpoint()?;
        let acoustics = crate::engine::audio::acoustics::AcousticScene::for_playback(
            &loaded.level,
            loaded.catalog.assets(),
        );
        crate::engine::resources::checkpoint()?;
        crate::engine::progress::stage("Gameplay ready / uploading scene");
        Ok(Self {
            world,
            physics,
            audio,
            acoustics,
            warning,
        })
    }
}
