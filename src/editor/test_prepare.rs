//! Private Test Map preparation builds an in-memory world without saving
//! sources or publishing a package. The compiler still validates final builds.
use crate::engine::{
    assets::AssetCatalog, level::LevelDef, loader::LoadedLevel, props::PropAssets,
};
use crate::game::CollisionWorld;

pub(super) struct PreparedTest {
    pub world: CollisionWorld,
    pub physics: super::test_session::PreparedPhysics,
    pub audio: crate::game::audio::WorldAudio,
    pub acoustics: crate::engine::audio::acoustics::AcousticScene,
    pub warning: String,
}

/// Validate the same authored schema, built-in references and bounded modules
/// used for final source admission, without asking for final lighting output.
pub(super) fn validate(level: &LevelDef, catalog: &AssetCatalog) -> Result<(), String> {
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
    pub fn prepare(loaded: &LoadedLevel, assets: &mut PropAssets) -> Result<Self, String> {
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
        let mut warnings = Vec::new();
        let collision =
            crate::engine::package::collision::CompiledCollision::from_level(&loaded.level);
        crate::engine::resources::checkpoint()?;
        let (navigation, _report) =
            crate::map_compiler::prepare_navigation(&loaded.level, &collision, 1, &mut warnings)?;
        crate::engine::resources::checkpoint()?;
        if let Some(forms) = &loaded.prop_hunt {
            forms.validate_routes(&loaded.level, &collision, &navigation)?;
        }
        let world = CollisionWorld::from_compiled_playable(&loaded.level, collision, navigation)?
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
        let physics = super::test_session::PreparedPhysics::prepare(loaded, &world, assets)?;
        crate::engine::resources::checkpoint()?;
        let warning = warnings.into_iter().take(4).collect::<Vec<_>>().join(" ");
        crate::engine::progress::stage("Preparing gameplay audio");
        let mut audio = crate::game::audio::WorldAudio::default();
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
