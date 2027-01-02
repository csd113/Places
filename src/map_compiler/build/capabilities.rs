//! Declare the package capabilities required by prepared semantics and stored records.

use crate::engine::level::LevelDef;
use crate::engine::package::archive::PendingEntry;
use crate::map_compiler::storage;

#[expect(
    clippy::too_many_lines,
    reason = "enumerate the complete manifest contract in a single pass"
)]
pub(super) fn required_capabilities(
    level: &LevelDef,
    entries: &[PendingEntry],
) -> Result<Vec<String>, String> {
    let mut required = vec![
        "zip-zstd-v1".to_string(),
        "geometry".to_string(),
        "props".to_string(),
        "collision".to_string(),
        "navigation".to_string(),
    ];
    if level.stairs.iter().any(|stair| stair.reverse) {
        required.push("reverse-stairs-v1".into());
    }
    if crate::engine::escalator::requires_fit_capability(level) {
        required.push(crate::engine::escalator::CAPABILITY.into());
    }
    if level.encounter.is_some() || level.spawn_points.iter().any(|p| p.zone.is_some()) {
        required.push("encounter-v1".into());
    }
    if level
        .encounter
        .as_ref()
        .is_some_and(|e| e.companion_count > 1)
    {
        required.push("encounter-groups-v1".into());
    }
    required.extend(crate::engine::package::world::mode_capabilities(level).map(str::to_owned));
    if level.uses_actor_lifecycle() {
        required.push("actor-lifecycle-v1".to_string());
    }
    if level.tools.crowbar {
        required.push("player-tools-v1".into());
    }
    if crate::engine::entities::npc_pistol::required(level) {
        required.push(crate::engine::rules::pistol::CAPABILITY.into());
    }
    if level.requires_entity_health_rules() {
        required.push("entity-health-rules-v1".into());
    }
    if level
        .sequences
        .iter()
        .any(|sequence| sequence.cinematic.is_some())
    {
        required.push("live-cinematics-v1".to_string());
    }
    if level.saving
        || !level.script_sources.is_empty()
        || crate::engine::loader::validation_has_checkpoints(level)
    {
        required.push("gameplay-checkpoints-v1".to_string());
    }
    if !level.script_sources.is_empty() {
        required.push("luau-v1".to_string());
        required.push("campaign-progress-v1".to_string());
        // Match the existing conservative host-API policy: a new scripted
        // package needs this player even when a dynamic call is not visible
        // through source text (aliases and computed table access are legal).
        required.push("campaign-reset-v1".to_string());
        required.push("world-observations-v1".to_string());
    }
    // New host calls and reveal-only semantics must not silently disappear
    // in an older player which understands the original Luau snapshot format.
    if !level.script_sources.is_empty()
        || level.props.iter().any(|prop| prop.components.iter().any(|component| {
            matches!(component, crate::engine::level::ComponentDef::LightResponse(response) if response.reveal_only)
        }))
        || level.spawn_templates.iter().any(|template| template.components.iter().any(|component| {
            matches!(component, crate::engine::level::ComponentDef::LightResponse(response) if response.reveal_only)
        }))
    {
        required.push("scene-actions-v1".to_string());
    }
    if !level.script_sources.is_empty()
        || level.props.iter().any(|prop| {
            prop.components
                .iter()
                .any(|component| matches!(component, crate::engine::level::ComponentDef::Carry(_)))
        })
        || level.spawn_templates.iter().any(|template| {
            template
                .components
                .iter()
                .any(|component| matches!(component, crate::engine::level::ComponentDef::Carry(_)))
        })
    {
        required.push("carry-assemblies-v1".to_string());
        if !level.script_sources.is_empty() {
            required.push("script-animation-v1".to_string());
        }
    }
    storage::declare_prop_storage(
        &mut required,
        entries
            .iter()
            .find(|entry| entry.name.ends_with(".props.recipe"))
            .map(|entry| entry.bytes.as_slice()),
    )?;
    if level
        .ceiling_lights
        .iter()
        .any(|fixture| fixture.switch_group.is_some())
    {
        required.push("light-circuits-v1".to_string());
    }
    if !level.elevators.is_empty() {
        required.push("elevators-v1".into());
    }
    if !level.transitions.is_empty() {
        required.push("project-transitions-v1".into());
    }
    if crate::engine::entities::logic::required(level) {
        required.push(crate::engine::entities::logic::CAPABILITY.into());
    }
    if level
        .global_illuminators
        .iter()
        .any(|light| light.visual.is_some())
    {
        required.push("celestial-visuals-v1".into());
    }
    if level.has_character_textures() {
        required.push("character-textures-v1".into());
    }
    if level.has_mannequin_pins() {
        required.push("miniature-pins-v1".into());
    }
    if level.has_shadow_only_entities() {
        required.push("shadow-only-v1".into());
    }
    if level
        .volumes
        .iter()
        .any(|volume| volume.item_receipt != crate::engine::level::ItemReceiptDef::Overlap)
    {
        required.push("item-receipts-v1".into());
    }
    if !level.wall_segments.is_empty() {
        required.push(crate::engine::package::manifest::ORIENTED_WALLS.into());
    }
    required.extend(crate::engine::package::world::audio_capabilities(level).map(str::to_owned));
    if !level.water.is_empty() {
        required.push("water-motion-v1".into());
    }
    if level.props.iter().any(|prop| prop.animated_door.is_some()) {
        required.push("animated-door-v1".into());
        required.push("animated-door-actions-v1".into());
    }
    if crate::engine::electrical_panel::present(level) {
        required.push(crate::engine::electrical_panel::CAPABILITY.into());
    }
    if level.props.iter().any(|prop| {
        prop.tall_guest
            .as_ref()
            .is_some_and(|guest| !guest.prey_targets.is_empty())
            || prop
                .feltling
                .as_ref()
                .is_some_and(|prey| prey.mode == crate::engine::feltling::Mode::Flee)
    }) {
        required.push("whole-prey-v1".into());
    }
    if level.props.iter().any(|prop| prop.tall_guest.is_some()) {
        required.push("tall-guest-v1".into());
    }
    if level.props.iter().any(|prop| prop.feltling.is_some()) {
        required.push("feltling-v1".into());
    }
    if crate::engine::ai::authoring::level_requires_shared_ai(level) {
        required.push("shared-ai-v1".into());
    }
    Ok(required)
}
