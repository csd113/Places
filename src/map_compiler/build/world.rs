//! Prepare static collision, navigation and render records under one captured asset scope.

use super::dependencies::resolve_build_materials;
use super::entries::{
    BlobMap, insert_blob, insert_plain_blob, profile_blobs, report_record_storage,
};
use crate::engine::level::LevelDef;
use crate::engine::package::collision::CompiledCollision;
use crate::engine::package::manifest::WorldEntries;
use crate::engine::package::mesh::write_mesh;
use crate::engine::package::props::write_props_with_stats;
use crate::engine::render::prepare_compiled_level_geometry;
use crate::map_compiler::asset_inputs::AssetInputs;
use crate::map_compiler::storage::factor_prepared_props;
use crate::map_compiler::{
    BuildReport, BuildRequest, navigation, navigation_cache, progress, record_phase,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

pub(super) fn prepare_world(
    request: &BuildRequest,
    asset_inputs: &AssetInputs,
    level: &LevelDef,
    hunt: Option<&crate::engine::prop_hunt::Forms>,
    exported_cache: Option<&Path>,
    report: &mut BuildReport,
) -> Result<(WorldEntries, BlobMap), String> {
    let mut blobs: BlobMap = BTreeMap::new();
    let navigation_started = Instant::now();
    progress::check_cancelled()?;
    progress::stage("preparing navigation and collision inputs");
    let navigation_cache::Prepared {
        bytes: navigation_bytes,
        inputs: navigation_inputs,
        solids,
    } = navigation_cache::prepare(
        request,
        exported_cache,
        level,
        hunt,
        &mut report.warnings,
        &mut report.cache_decisions,
    )?;
    // Optional cache diagnostics must not make an otherwise valid large map
    // exceed the compiler-metadata record limit.
    if navigation_cache::fits_provenance_record(navigation_inputs.len()) {
        drop(insert_plain_blob(
            &mut blobs,
            navigation_cache::ENTRY,
            navigation_inputs,
            "compiler-inputs",
        )?);
    }
    let navigation_name = insert_blob(&mut blobs, navigation_bytes, ".navigation", "navigation")?;
    record_phase(
        &mut report.phases,
        "navigation_collision_inputs",
        navigation_started,
    );
    progress::check_cancelled()?;
    progress::stage("preparing geometry and fixture placement");
    let geometry_started = Instant::now();
    let catalog = asset_inputs.catalog();
    let asset_root = asset_inputs.root();
    let build = asset_inputs.with_prepared(|assets, textures| {
        let materials = resolve_build_materials(level, catalog, asset_root, textures)?;
        let prepared = prepare_compiled_level_geometry(level, catalog, assets, &materials)?;
        if std::env::var_os("PLACES_COMPILER_MEMORY").is_some() {
            let stats = assets.stats();
            crate::engine::logging::info(format_args!(
                "[compiler-memory] stage=geometry_prepared model_geometry_skin_bytes={} model_texture_bytes={} encoded_input_bytes={}",
                stats.geometry_and_skin_bytes, stats.texture_bytes, stats.encoded_input_bytes,
            ));
        }
        Ok(prepared)
    })?;
    record_phase(&mut report.phases, "geometry", geometry_started);
    progress::check_cancelled()?;
    progress::stage("encoding world records");
    let encoding_started = Instant::now();
    let mesh = insert_blob(&mut blobs, write_mesh(&build.mesh)?, ".mesh", "mesh")?;
    let (props_bytes, stats) = write_props_with_stats(&build.batches)?;
    let props = insert_blob(&mut blobs, props_bytes, ".props", "props")?;
    let (collision, oriented_collision) = solids.publish(&mut blobs);
    let mut world = WorldEntries {
        mesh,
        props,
        collision,
        oriented_collision,
        navigation: navigation_name,
    };
    report_record_storage(&world, &blobs, stats);
    drop(build);
    record_phase(&mut report.phases, "encode_records", encoding_started);

    let sharing_started = Instant::now();
    progress::check_cancelled()?;
    progress::stage("sharing prepared prop records");
    factor_prepared_props(&mut world, &mut blobs, &request.out, request.compact)?;
    profile_blobs("factored_records", &blobs);
    record_phase(&mut report.phases, "share_prepared_props", sharing_started);

    Ok((world, blobs))
}

/// Bakes one level's navigation grid and reports placement problems.
///
/// Classes are the reference humanoid plus every distinct `nav_agent` body the
/// level authors (props and spawn templates); `nav_obstacle` components add
/// explicit boxes. A `nav_agent`-carrying entity or spawn point that has no
/// navigable cell for its class is reported as a build warning naming it,
/// because an actor that cannot navigate is an authoring defect, not a load
/// failure of an otherwise valid map.
#[expect(
    clippy::too_many_lines,
    reason = "navigation preparation and its per-placement diagnostics share the resolved classes"
)]
pub fn prepare_navigation(
    level: &LevelDef,
    collision: &CompiledCollision,
    workers: usize,
    warnings: &mut Vec<String>,
) -> Result<(crate::engine::nav::NavMesh, navigation::NavBakeReport), String> {
    use crate::engine::level::ComponentDef;
    let doors = crate::engine::door::Doors::from_level(level);
    let surfaces = crate::engine::level::LevelSurfaces::new(level);
    let mut classes = vec![crate::engine::nav::reference_class()];
    let register_profile =
        |registered_classes: &mut Vec<crate::engine::package::navigation::NavClass>,
         class: crate::engine::package::navigation::NavClass|
         -> Result<(), String> {
            if registered_classes
                .iter()
                .any(|existing| existing.matches(&class))
            {
                return Ok(());
            }
            if registered_classes.len() >= crate::engine::package::MAX_NAV_CLASSES {
                return Err(format!(
                    "level authors more than {} distinct nav_agent bodies; the navigation record \
                 supports at most that many baked classes",
                    crate::engine::package::MAX_NAV_CLASSES
                ));
            }
            registered_classes.push(class);
            Ok(())
        };
    let profile_class =
        |component: &ComponentDef| -> Option<crate::engine::package::navigation::NavClass> {
            if let ComponentDef::NavAgent {
                radius,
                height,
                step_height,
                max_slope,
                speed_mps: _,
            } = component
            {
                return crate::engine::package::navigation::NavClass::new(
                    *radius,
                    *height,
                    *step_height,
                    *max_slope,
                );
            }
            None
        };
    let profile_of = |component: &ComponentDef| -> Option<crate::engine::nav::NavAgentProfile> {
        if let ComponentDef::NavAgent {
            radius,
            height,
            step_height,
            max_slope,
            speed_mps: _,
        } = component
        {
            return Some(crate::engine::nav::NavAgentProfile {
                radius: *radius,
                height: *height,
                step_height: *step_height,
                max_slope: *max_slope,
                can_open_doors: false,
            });
        }
        None
    };
    for prop in &level.props {
        if prop.feltling.is_some() {
            register_profile(&mut classes, crate::engine::feltling::navigation_class())?;
        }
        if prop.tall_guest.is_some() {
            register_profile(&mut classes, crate::engine::tall_guest::navigation_class())?;
        }
        for component in &prop.components {
            if let Some(class) = profile_class(component) {
                register_profile(&mut classes, class)?;
            }
        }
    }
    for template in &level.spawn_templates {
        for component in &template.components {
            if let Some(class) = profile_class(component) {
                register_profile(&mut classes, class)?;
            }
        }
    }
    let mut obstacles = crate::engine::elevator::navigation_obstacles(level);
    for prop in &level.props {
        for component in &prop.components {
            let ComponentDef::NavObstacle { size, affects_nav } = component else {
                continue;
            };
            if !*affects_nav {
                continue;
            }
            // Explicit obstacle dimensions have historically been world metres;
            // the default follows the prop's scale. Undo that scale only for
            // the explicit box before applying the shared placement matrix.
            let body_size = size.map_or_else(
                || {
                    prop.size
                        .unwrap_or(crate::engine::level::PROP_FALLBACK_SIZE)
                },
                |dimensions| dimensions.map(|value| value / prop.scale),
            );
            let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
            let bounds = prop.placement_bounds(base_y, body_size);
            obstacles.push(crate::engine::collision::WallAabb::with_y(
                bounds.min[0],
                bounds.min[1],
                bounds.min[2],
                bounds.max[0] - bounds.min[0],
                bounds.max[1] - bounds.min[1],
                bounds.max[2] - bounds.min[2],
            ));
        }
    }
    let navigation_floor = crate::engine::level::WalkableFloor::with_elevator_landings(level);
    let input = crate::map_compiler::navigation::NavBakeInput {
        level,
        walls: &collision.walls,
        floor: &navigation_floor,
        ceiling: &collision.ceiling,
        doors: &doors,
        classes: &classes,
        obstacles: &obstacles,
        walk_proxies: &[],
    };
    let options = crate::map_compiler::navigation::NavBakeOptions {
        cell_m: crate::map_compiler::navigation::DEFAULT_NAV_CELL_M,
        workers,
    };
    let (grid, report) = crate::map_compiler::navigation::bake(&input, &options)?;
    if report.walkable_cells.first().copied().unwrap_or(0) == 0 {
        warnings.push(format!("{} navigation baked no walkable cells", level.id));
    }
    // Placement diagnostics: every actor body and spawn point must have a
    // navigable cell, or the encounter that uses it can never move.
    let mesh = crate::engine::nav::NavMesh::from_record(grid)?;
    let no_doors = crate::engine::nav::NoDoors;
    let check =
        |what: &str, profile: &crate::engine::nav::NavAgentProfile, position: glam::Vec3| {
            let mut placement_warnings = Vec::new();
            let Some(class) = mesh.class_index(&profile.class()) else {
                placement_warnings.push(format!(
                    "{} navigation has no baked class for {what}",
                    level.id
                ));
                return placement_warnings;
            };
            if mesh
                .nearest(class, position, 2.0, 2.0, &no_doors, profile.can_open_doors)
                .is_none()
            {
                placement_warnings.push(format!(
                    "{} navigation: {what} at ({:.2}, {:.2}) has no navigable placement",
                    level.id, position.x, position.z
                ));
            }
            placement_warnings
        };
    let ids = level.prop_instance_ids();
    for (index, prop) in level.props.iter().enumerate() {
        let Some(profile) = prop.components.iter().find_map(&profile_of) else {
            continue;
        };
        let id = ids.get(index).map_or(prop.model.as_str(), String::as_str);
        let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y;
        warnings.extend(check(
            &format!("`{id}`"),
            &profile,
            glam::Vec3::new(prop.x, base_y, prop.z),
        ));
    }
    for point in &level.spawn_points {
        let Some(template) = level
            .spawn_templates
            .iter()
            .find(|template| template.id == point.template)
        else {
            continue;
        };
        let Some(profile) = template.components.iter().find_map(&profile_of) else {
            continue;
        };
        let base_y = point
            .y
            .filter(|y| y.is_finite())
            .unwrap_or_else(|| surfaces.floor_y_at(point.x, point.z).unwrap_or(0.0));
        warnings.extend(check(
            &format!("spawn point `{}`", point.id),
            &profile,
            glam::Vec3::new(point.x, base_y, point.z),
        ));
    }
    Ok((mesh, report))
}
