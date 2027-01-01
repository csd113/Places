//! Ordered level-admission facade. Domain checks preserve the historical first error.

mod entities;
pub use entities::{
    BindingRole, BindingTarget, binding_targets, collect_sequence_owners, named_spawn_ids,
};
mod environment;
mod geometry;
mod lighting;
mod motion;
pub(super) mod props;

pub use entities::MAX_LIFETIME_SECONDS;
pub use entities::{authored_audio_references, validate_installed_audio};
pub use entities::{script_calls, validation_has_checkpoints};
pub use geometry::point_buried_in_wall;

use crate::engine::level::LevelDef;
use crate::engine::loader::validate_prop_physics;
use crate::engine::package::collision::CompiledCollision;
use entities::{
    validate_audio_references, validate_bindings, validate_effects, validate_instance_ids,
    validate_sequences, validate_sound_emitters, validate_spawns, validate_timers,
    validate_volumes, validate_zero_delay_cycles,
};
use environment::{
    validate_animated_emissions, validate_element_limits, validate_fog_regions,
    validate_global_illuminators, validate_header, validate_materials, validate_sky,
    validate_void_walls,
};
use geometry::{
    validate_architecture, validate_decal_surfaces, validate_decals, validate_floor_regions,
    validate_geometry_budget, validate_ladders, validate_rooms, validate_surface_shine,
    validate_walls, validate_water,
};
use lighting::{validate_ceiling_lights, validate_prop_lights};
use motion::{validate_doors, validate_floats, validate_routes};
use props::validate_props;

/// Validates level schema, format version, and physical dimensions.
///
/// Preserves intentional overlapping/intersecting geometry without snapping or
/// rejecting. The checks run in their historical order, so the first reported
/// problem is unchanged.
/// # Errors
///
/// Returns the first problem found: an unsupported format version, a missing or
/// duplicate id, non-finite or out-of-range dimensions, a prop outside its
/// budgets, or malformed openings and patches.
pub fn validate_level(level: &LevelDef) -> Result<(), String> {
    validate_using(level, &motion::Geometry::new(level), RigCheck::Installed)
}

#[derive(Clone, Copy)]
enum RigCheck {
    Installed,
    WithVerifiedInputs,
}

/// The package player completes the rig checks when constructing the actual
/// actors from verified dependencies. No prompt or decoder sees them earlier.
pub(in crate::engine) fn validate_play_layout(level: &LevelDef) -> Result<(), String> {
    validate_using(
        level,
        &motion::Geometry::new(level),
        RigCheck::WithVerifiedInputs,
    )
}

/// Re-check visits against the collision that will be installed, including
/// any actors and routes changed by a transfer. No static record is rebuilt.
pub fn validate_installed_level(
    level: &LevelDef,
    collision: &CompiledCollision,
) -> Result<(), String> {
    validate_using(
        level,
        &motion::Geometry::Checked(collision),
        RigCheck::Installed,
    )
}

/// Only for the unchanged semantics of a freshly admitted member. The
/// installed collision can differ from the author's derived geometry. Live
/// scripts, filters and sounds are rechecked here. Constructing the actual
/// posed actors from synchronized inputs performs their rig checks.
pub fn validate_admitted_visit(
    level: &LevelDef,
    collision: &CompiledCollision,
) -> Result<(), String> {
    let _work = crate::engine::perf::workload::span("validate_visit", 1);
    let geometry = motion::Geometry::Checked(collision);
    crate::engine::scripting::validate_sources(level)?;
    validate_doors(level, &geometry)?;
    entities::validate_installed_item_filters(level)?;
    validate_audio_references(level)?;
    validate_routes(level, &geometry)
}

fn validate_using(
    level: &LevelDef,
    geometry: &motion::Geometry<'_>,
    rigs: RigCheck,
) -> Result<(), String> {
    let _work = crate::engine::perf::workload::span("validate", 1);
    let mut timing = crate::engine::perf::loading::StageTimer::new("level-validation");
    validate_general(level)?;
    timing.step("header-environment");
    validate_global_illuminators(level)?;
    timing.step("global-lights");
    validate_rooms(level)?;
    validate_surface_shine(level)?;
    validate_floor_regions(level)?;
    validate_water(level)?;
    validate_ladders(level)?;
    validate_walls(level)?;
    crate::engine::level::zombie_horde::validate_authoring(level)?;
    crate::engine::game_mode::validate_authoring(level)?;
    crate::engine::level::construction::validate(level)?;
    timing.step("rooms-walls-construction");
    validate_architecture(level)?;
    timing.step("architecture");
    validate_ceiling_lights(level)?;
    timing.step("ceiling-lights");
    validate_props(level, rigs)?;
    timing.step("props");
    validate_prop_physics(level)?;
    timing.step("prop-physics");
    validate_prop_lights(level)?;
    timing.step("prop-lights");
    // Door and route checks can materialize the full collision grid.
    validate_geometry_budget(level)?;
    timing.step("geometry-budget");
    validate_doors(level, geometry)?;
    crate::engine::elevator::validate(level)?;
    timing.step("doors");
    validate_effects(level)?;
    timing.step("effects");
    let mut index = validate_instance_ids(level)?;
    index.sequence_owners = collect_sequence_owners(level);
    validate_volumes(level, &index)?;
    validate_checkpoint_volumes(level)?;
    validate_sound_emitters(level)?;
    validate_timers(level)?;
    validate_spawns(level, &index)?;
    validate_bindings(level, &index)?;
    validate_audio_references(level)?;
    validate_sequences(level, &index)?;
    validate_zero_delay_cycles(level, &index)?;
    timing.step("instances-gameplay");
    validate_routes(level, geometry)?;
    timing.step("routes");
    validate_floats(level)?;
    timing.step("floats");
    validate_decals(level)?;
    validate_decal_surfaces(level)?;
    timing.step("decals");
    validate_animated_emissions(level)?;
    validate_fog_regions(level)?;
    validate_void_walls(level)?;
    timing.step("environment-tail");
    Ok(())
}

// Save already has a validated typed scene. Only the installed lookups
// can become invalid without changing that scene.
pub fn validate_live_level_assets(level: &LevelDef) -> Result<(), String> {
    props::validate_installed_rigs(level)?;
    entities::validate_installed_item_filters(level)?;
    validate_installed_audio(authored_audio_references(level))?;
    let selected = crate::engine::audio::LevelAudio::from(level);
    if !selected.is_empty() {
        selected.validate(crate::engine::paths::assets()?)?;
    }
    Ok(())
}

fn validate_general(level: &LevelDef) -> Result<(), String> {
    validate_header(level)?;
    level.health.validate().map_err(|error| error.to_string())?;
    level.tools.validate()?;
    if let Some(mode) = &level.game_mode {
        mode.validate()?;
    }
    crate::engine::entities::encounter::validate(level)?;
    crate::engine::entities::npc_pistol::validate(level)?;
    validate_acoustics(level)?;
    if level.transitions.len() > 256 {
        return Err("Too many level transition destinations".into());
    }
    let mut transition_ids = std::collections::BTreeSet::new();
    for target in &level.transitions {
        crate::engine::project::validate_id(target)?;
        if !transition_ids.insert(target) {
            return Err("Duplicate level transition destination".into());
        }
    }
    crate::engine::scripting::validate_sources(level)?;
    validate_element_limits(level)?;
    validate_materials(level)?;
    validate_sky(level)?;
    if let Some(environment) = level.environment {
        environment.validate()?;
    }
    if level.weather_alternate.is_some() && level.weather.is_none() {
        return Err("weather_alternate requires authored default weather".to_string());
    }
    if let Some(cycle) = &level.weather_cycle {
        cycle.validate()?;
        if !level
            .weather
            .as_ref()
            .zip(level.weather_alternate.as_ref())
            .is_some_and(|(base, alternate)| {
                crate::engine::weather::strength_compatible(base, alternate)
            })
        {
            return Err("weather_cycle requires weather and weather_alternate with equal count and material".to_string());
        }
    }
    for (name, authored_weather) in [
        ("weather", level.weather.as_ref()),
        ("weather_alternate", level.weather_alternate.as_ref()),
    ] {
        let Some(weather) = authored_weather else {
            continue;
        };
        weather.snowfall().validate().map_err(|error| {
            if name == "weather" {
                error
            } else {
                format!("{name}: {error}")
            }
        })?;
        if weather.snowfall().storm_severity > 0.0
            && crate::engine::weather::shelter_count(level)
                > crate::engine::weather::MAX_STORM_SHELTERS
        {
            return Err("storm weather supports at most 32 ceiling/roof shelters".to_string());
        }
    }
    Ok(())
}

fn validate_acoustics(level: &LevelDef) -> Result<(), String> {
    if level.acoustic_materials.len() > 256 || level.doors.len() > 256 {
        return Err("Acoustics supports at most 256 material overrides and 256 doors".into());
    }
    let mut acoustic_ids = std::collections::BTreeSet::new();
    for material in &level.acoustic_materials {
        let id = &material.material;
        if !acoustic_ids.insert(id) {
            return Err("Duplicate acoustic material override".into());
        }
        if id.is_empty() || id.len() > 256 || !id.contains(':') {
            return Err("Acoustic material requires an existing logical material ID".into());
        }
        material.properties().validate()?;
    }
    for room in &level.rooms {
        room.acoustics.validate()?;
    }
    Ok(())
}

fn validate_checkpoint_volumes(level: &LevelDef) -> Result<(), String> {
    use crate::engine::level::{ActionDef, LevelSurfaces, TriggerFilterDef};
    let surfaces = LevelSurfaces::new(level);
    for volume in &level.volumes {
        if !matches!(volume.filter, TriggerFilterDef::Player)
            || !volume
                .bindings
                .iter()
                .flat_map(|binding| &binding.actions)
                .any(|action| matches!(action, ActionDef::SaveCheckpoint { name: _ }))
        {
            continue;
        }
        let (x0, x1, z0, z1) = volume.bounds();
        let floor = surfaces
            .floor_y_at(f32::midpoint(x0, x1), f32::midpoint(z0, z1))
            .ok_or("Player checkpoint must have a supported floor at its centre")?;
        let (bottom, top) = volume.resolved_y_bounds(level);
        if bottom > floor || top <= floor {
            return Err("Player checkpoint volume must include the floor at its centre".into());
        }
    }
    Ok(())
}
