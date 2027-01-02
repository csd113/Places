//! Trigger occupancy and item filters against installed assets and authored identities.

use super::LevelIndex;
use super::rect_overlaps_room;
use crate::engine::level::LevelDef;
use crate::engine::props::catalog::PropCatalog;

fn validate_volume_filter(
    context: &str,
    level: &LevelDef,
    filter: &crate::engine::level::TriggerFilterDef,
    level_index: &LevelIndex<'_>,
    catalog: &mut Option<PropCatalog>,
) -> Result<(), String> {
    if let crate::engine::level::TriggerFilterDef::Entity { instance } = filter {
        if !level_index.named_spawns.contains(instance.as_str())
            && !level_index
                .entities
                .get(instance)
                .is_some_and(|facts| !facts.is_timer && !facts.is_volume && facts.logic.is_none())
        {
            return Err(format!(
                "{context} filter entity `{instance}` must name a placed entity with a world position or an authored named spawn"
            ));
        }
        return Ok(());
    }
    let crate::engine::level::TriggerFilterDef::Item {
        asset,
        instance,
        held: _,
    } = filter
    else {
        return Ok(());
    };
    if let Some(asset_id) = asset {
        validate_filter_asset(context, asset_id, catalog)?;
    }
    if let Some(instance_id) = instance {
        let ids = level.prop_instance_ids();
        let prop = ids
            .iter()
            .position(|id| id == instance_id)
            .and_then(|index| level.props.get(index))
            .filter(|prop| prop.is_physics_movable())
            .ok_or_else(|| {
                format!(
                    "{context} filter instance `{instance_id}` must name a movable physical prop"
                )
            })?;
        if asset
            .as_deref()
            .is_some_and(|required| required != prop.model)
        {
            return Err(format!(
                "{context} filter asset and instance selectors refer to different item types"
            ));
        }
    }
    Ok(())
}

fn validate_filter_asset(
    context: &str,
    asset_id: &str,
    catalog: &mut Option<PropCatalog>,
) -> Result<(), String> {
    if !crate::engine::assets::is_valid_asset_id(asset_id)
        || !catalog
            .get_or_insert_with(PropCatalog::load_default)
            .contains(asset_id)
    {
        return Err(format!(
            "{context} filter names unknown item asset `{asset_id}`"
        ));
    }
    Ok(())
}

pub fn validate_installed_item_filters(level: &LevelDef) -> Result<(), String> {
    let mut catalog = None;
    for (index, volume) in level.volumes.iter().enumerate() {
        if let crate::engine::level::TriggerFilterDef::Item {
            asset: Some(asset_id),
            instance: _,
            held: _,
        } = &volume.filter
        {
            let context = format!("Trigger volume {index} (`{}`)", volume.instance_id(index));
            validate_filter_asset(&context, asset_id, &mut catalog)?;
        }
    }
    Ok(())
}

/// Authored trigger volumes: count, geometry, vertical bounds and room
/// containment.
///
/// A trigger is a real volume with an effect, so the checks mirror the water
/// volumes and ladders: the footprint must be finite and positive, the
/// resolved top strictly above the resolved bottom, and the volume must
/// overlap a room section. What each volume's `enter_volume`/`exit_volume`
/// bindings do is validated with every other binding.
pub(in crate::engine::loader::validation) fn validate_volumes(
    level: &LevelDef,
    index: &LevelIndex<'_>,
) -> Result<(), String> {
    if level.timers.len() > crate::engine::level::MAX_LEVEL_TIMERS {
        return Err(format!(
            "Level contains too many timers: {} (limit: {})",
            level.timers.len(),
            crate::engine::level::MAX_LEVEL_TIMERS
        ));
    }
    if u64::try_from(level.volumes.len()).unwrap_or(u64::MAX)
        > crate::engine::level::MAX_LEVEL_AREA_TRIGGERS
    {
        return Err(format!(
            "Level contains too many trigger volumes: {} (limit: {})",
            level.volumes.len(),
            crate::engine::level::MAX_LEVEL_AREA_TRIGGERS
        ));
    }
    // Share one lazy lookup within this pass. Commit and save must still
    // recheck the current installation independently of the draft.
    let mut catalog = None;
    for (i, volume) in level.volumes.iter().enumerate() {
        let context = format!("Trigger volume {i} (`{}`)", volume.instance_id(i));
        validate_volume_filter(&context, level, &volume.filter, index, &mut catalog)?;
        if volume
            .dwell_seconds
            .is_some_and(|s| !s.is_finite() || s <= 0.0 || s > 3600.0)
        {
            return Err(format!(
                "{context} dwell must be positive and at most one hour"
            ));
        }
        if !volume.x.is_finite()
            || !volume.z.is_finite()
            || !volume.width.is_finite()
            || !volume.depth.is_finite()
        {
            return Err(format!(
                "{context} position and size must be finite numbers"
            ));
        }
        if volume.width <= 0.0 || volume.depth <= 0.0 {
            return Err(format!("{context} width and depth must be positive"));
        }
        for (name, value) in [("bottom_y", volume.bottom_y), ("top_y", volume.top_y)] {
            if value.is_some_and(|height| !height.is_finite()) {
                return Err(format!(
                    "{context} {name} must be a finite number when specified"
                ));
            }
        }
        let (bottom, top) = volume.resolved_y_bounds(level);
        if !bottom.is_finite() || !top.is_finite() || top <= bottom {
            return Err(format!(
                "{context} top_y ({top:.2} m) must be above its bottom_y ({bottom:.2} m)"
            ));
        }
        if !rect_overlaps_room(level, volume.bounds()) {
            return Err(format!("{context} lies outside every room section"));
        }
    }
    Ok(())
}
