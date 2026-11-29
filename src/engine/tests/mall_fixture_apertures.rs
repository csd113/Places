//! Two small installed GLBs and a one-room CPU light probe. Protects the
//! shared native registry contract without a renderer, map export or lightmap.
use super::LevelLighting;
use crate::engine::{
    assets::AssetCatalog,
    level::LevelDef,
    lighting::{LightColor, fixture_profile},
    loader::PropCatalog,
    props::PropAssets,
};

#[test]
fn mall_fixture_emitters_clear_housings_and_cast_downward() -> Result<(), String> {
    let catalog = AssetCatalog::load_default();
    let props = PropCatalog::load_default();
    let mut assets = PropAssets::load_default();
    let mut level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"mall_fixture_probe","name":"Fixture probe",
        "spawn":{"x":2,"z":2},"rooms":[{"x":0,"z":0,"width":4,"depth":4,"height":3}],
        "ceiling_lights":[{"fixture":"mall:atrium_flush_tray","x":2,"y":2.75,"z":2}]}"#,
    )
    .map_err(|error| error.to_string())?;
    for (id, nominal_range) in [
        ("mall:atrium_flush_tray", 6.5_f32),
        ("mall:shop_recessed_downlight", 5.0_f32),
    ] {
        assert!(catalog.fixture_sheet_path(id).is_some());
        let profile = fixture_profile(id);
        let model = props.get(profile.model.ok_or("missing Mall housing mapping")?);
        let asset = assets.resolve(model.model.as_deref().ok_or("missing Mall GLB")?)?;
        let (min, max) = asset.model.bounds().ok_or("missing Mall housing bounds")?;
        let [_, body_min, _] = min;
        let [_, body_max, _] = max;
        let (clear_y, _) = profile.emitter_override.ok_or("missing Mall emitter")?;
        assert!((body_max + profile.model_offset_y).abs() < 0.0001);
        assert!(clear_y < body_min, "{id}: emission must originate in air");
        assert_eq!(profile.emissive_slots, &[4]);
        assert!(asset.model.submeshes.iter().any(|part| part.material == 4));
        let authored = level.ceiling_lights.first_mut().ok_or("missing fixture")?;
        id.clone_into(&mut authored.fixture);
        authored.enabled = true;
        authored.range = None;
        authored.color = None;
        let lighting = LevelLighting::bake(&level);
        let [source] = lighting.lights() else {
            return Err("expected a single Mall emitter".into());
        };
        assert!(!source.source.caustics);
        assert!((source.range() - nominal_range).abs() < 0.0001);
        assert_eq!(source.color(), LightColor::rgb(1.0, 0.96, 0.90));
        let below = lighting.bake_terms(2.0, 0.01, 2.0).pool;
        let above = lighting.bake_terms(2.0, 2.95, 2.0).pool;
        assert!(
            below.r > 0.02 && above.r < 0.001,
            "{id}: {below:?} / {above:?}"
        );
        let disabled = level.ceiling_lights.first_mut().ok_or("missing fixture")?;
        disabled.enabled = false;
        disabled.emission = Some(1.3);
        disabled.range = Some(3.5);
        disabled.color = Some(LightColor::WHITE);
        assert!((disabled.emission_intensity() - 1.3).abs() < 0.0001);
        let dark = LevelLighting::bake(&level);
        let [disabled_source] = dark.lights() else {
            return Err("expected a retained disabled emitter".into());
        };
        assert!(!disabled_source.is_active());
        assert!((disabled_source.range() - 3.5).abs() < 0.0001);
        assert_eq!(disabled_source.color(), LightColor::WHITE);
        assert!(dark.bake_terms(2.0, 0.01, 2.0).pool.r < 0.001);
    }
    Ok(())
}
