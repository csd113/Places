//! Protects Pool's native startup failure: door meshes plus distinct portable
//! models exhausted the old sixteen-slot cache despite the object budget.
//! Eighteen untextured single triangles exercise real admission, shared meshes,
//! stable handles and eviction. Aggregate/overflow checks use lengths only.
//! No assets, GPU, physics simulation or map bake; a few KiB and milliseconds.

use std::sync::Arc;

use crate::engine::gltf::{PropModel, PropSubmesh, PropVertex};
use crate::engine::materials::{MaterialAlpha, MaterialEmission, MaterialResponse};
use crate::engine::props::LoadedPropAsset;

use super::{
    DynamicScene, MAX_DYNAMIC_INDEX_COUNT, MAX_DYNAMIC_VERTEX_COUNT, SpawnOrientation,
    aggregate_geometry_admitted,
};

fn triangle() -> PropModel {
    PropModel {
        vertices: [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
            .map(|pos| PropVertex {
                pos,
                normal: None,
                color: [1.0; 4],
                uv: [0.0; 2],
            })
            .to_vec(),
        indices: vec![0, 1, 2],
        submeshes: vec![PropSubmesh {
            double_sided: false,
            response: MaterialResponse::default(),
            material: 0,
            texture: None,
            emission: MaterialEmission::default(),
            alpha: MaterialAlpha::OPAQUE,
            first_index: 0,
            index_count: 3,
        }],
        triangles: 1,
        materials: 1,
        ..PropModel::default()
    }
}

#[test]
fn distinct_portable_meshes_fit_beside_reserved_doors_and_keep_live_handles() -> Result<(), String>
{
    let mut scene = DynamicScene::new();
    let reserved = scene
        .register_model("door:frame", &triangle(), Vec::new(), &[])
        .ok_or("reserved door mesh refused")?;
    let door = scene
        .spawn_registered(reserved, [0.0; 3], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("reserved door object refused")?;
    let mut live = Vec::new();
    for index in 0usize..17 {
        let asset = Arc::new(LoadedPropAsset {
            model_path: format!("portable-{index}"),
            model: triangle(),
        });
        let id = scene
            .spawn(&asset, [0.0; 3], 0.0, 1.0, 0.0)
            .ok_or_else(|| format!("distinct portable mesh {index} refused"))?;
        live.push((id, asset));
    }
    assert_eq!(scene.mesh_count(), 18, "door and all portable models fit");
    let (removed, asset) = live.pop().ok_or("missing portable fixture")?;
    assert!(scene.despawn(removed), "portable object must despawn");
    let replacement = Arc::new(LoadedPropAsset {
        model_path: "replacement".into(),
        model: triangle(),
    });
    assert!(
        scene.spawn(&replacement, [0.0; 3], 0.0, 1.0, 0.0).is_some(),
        "unused asset mesh slot is reusable"
    );
    assert_eq!(scene.mesh_count(), 18, "eviction must not grow the table");
    assert!(
        scene.get(removed).is_none(),
        "stale object handle stays stale"
    );
    assert_eq!(
        scene.get(door).map(|object| object.mesh_index),
        Some(reserved),
        "registered door slot must stay stable"
    );
    for (id, original) in live {
        assert_eq!(
            scene.get(id).map(|object| &object.mesh.model_path),
            Some(&original.model_path),
            "live objects must keep their original mesh"
        );
    }
    assert!(
        scene.spawn(&asset, [0.0; 3], 0.0, 1.0, 0.0).is_some(),
        "a previously evicted asset can be admitted again"
    );
    Ok(())
}

#[test]
fn aggregate_dynamic_geometry_keeps_the_previous_footprint_and_refuses_overflow() {
    assert!(
        aggregate_geometry_admitted(std::iter::once((
            MAX_DYNAMIC_VERTEX_COUNT,
            MAX_DYNAMIC_INDEX_COUNT,
        )))
        .is_ok(),
        "exact aggregate geometry limits remain admissible"
    );
    for (counts, reason) in [
        ([(MAX_DYNAMIC_VERTEX_COUNT, 0), (1, 0)], "vertices"),
        ([(0, MAX_DYNAMIC_INDEX_COUNT), (0, 1)], "indices"),
        ([(usize::MAX, 0), (1, 0)], "overflow"),
    ] {
        let error = aggregate_geometry_admitted(counts.into_iter())
            .err()
            .unwrap_or_default();
        assert!(
            error.contains(reason),
            "aggregate refusal must identify {reason}; got {error}"
        );
    }
}

fn assert_probe_path_dependency(
    lighting: &crate::engine::lighting::LevelLighting,
    bounds: crate::engine::spatial::Aabb,
) {
    use crate::engine::{
        lighting::{
            entity_receivers::visibility_affects,
            probes::{ProbeField, ProbeSample},
        },
        spatial::Aabb,
    };
    let field = ProbeField {
        min: [1.0, -0.5, -0.5],
        cell_m: 1.0,
        dims: [1; 3],
        probes: vec![ProbeSample {
            irradiance: [1.0; 3],
            axis: [0.5; 2],
            ..ProbeSample::default()
        }],
        local_direct: None,
        switchable_indirect: Vec::new(),
    };
    let dirty = Aabb {
        min: [0.9, 0.0, -0.05],
        max: [1.1, 0.1, 0.05],
    };
    assert!(
        !visibility_affects(lighting, None, bounds, dirty),
        "the blocker misses direct source paths"
    );
    assert!(
        visibility_affects(lighting, Some(&field), bounds, dirty),
        "probe-to-anchor support remains a visibility dependency"
    );
}

// Essential Pool regression: unrelated caster revisions must retain a stationary
// receiver, while contact paths, lost revisions, motion and source edits refresh.
// One untextured triangle and a tiny light fixture use no assets/GPU/map bake.
#[test]
fn receiver_visibility_tracks_relevant_bounds_and_observed_revisions() -> Result<(), String> {
    use super::EntityLightingRefreshContext;
    use crate::engine::render::common::dynamic_visibility::DynamicVisibility;
    use crate::engine::{level::LevelDef, lighting::LevelLighting, spatial::Aabb};
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"receiver","name":"Receiver",
        "spawn":{"x":0,"z":0},"rooms":[{"x":-2,"z":-2,"width":4,"depth":4,"height":4}],
        "ceiling_lights":[{"fixture":"core:pool_light_round","x":0,"z":0,"y":3}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let lighting = LevelLighting::bake(&level);
    let bounds = Aabb {
        min: [-0.1, 0.0, -0.1],
        max: [0.1, 0.2, 0.1],
    };
    assert_probe_path_dependency(&lighting, bounds);
    let mut scene = DynamicScene::new();
    let mesh = scene
        .register_model("caster", &triangle(), Vec::new(), &[])
        .ok_or("mesh refused")?;
    let caster = scene
        .spawn_registered(mesh, [10.0, 1.0, 0.0], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("caster refused")?;
    let opposite = scene
        .spawn_registered(
            mesh,
            [-10.0, 1.0, 0.0],
            SpawnOrientation::YAW_ONLY,
            0.0,
            1.0,
        )
        .ok_or("opposite caster refused")?;
    let mut visibility = DynamicVisibility::new();
    assert!(visibility.sync(&scene)?);
    let key = |current_visibility: &DynamicVisibility, previous, model, revision| {
        EntityLightingRefreshContext::new(
            &lighting,
            None,
            None,
            Some(current_visibility),
            Some(revision),
        )
        .key(model, bounds, [0.0; 3], None, previous, None)
        .ok_or("key missing")
    };
    let first = key(&visibility, None, glam::Mat4::IDENTITY, 1)?;
    assert!(scene.set_transform(caster, [11.0, 1.0, 0.0], 0.0, 1.0));
    assert!(scene.set_transform(opposite, [-11.0, 1.0, 0.0], 45.0, 2.0));
    assert!(visibility.sync(&scene)?);
    let unrelated = key(&visibility, Some(first), glam::Mat4::IDENTITY, 1)?;
    assert!(
        !unrelated.spatial_changed(Some(first)),
        "off-path movement retains exact lighting"
    );
    assert!(scene.set_transform(caster, [12.0, 1.0, 0.0], 0.0, 1.0));
    assert!(visibility.sync(&scene)?);
    let repeated = key(&visibility, Some(unrelated), glam::Mat4::IDENTITY, 1)?;
    assert!(
        !repeated.spatial_changed(Some(unrelated)),
        "observed revisions advance even on reuse"
    );
    assert!(scene.set_transform(caster, [0.0, 1.0, 0.0], 0.0, 1.0));
    assert!(visibility.sync(&scene)?);
    let blocked = key(&visibility, Some(repeated), glam::Mat4::IDENTITY, 1)?;
    assert!(
        blocked.spatial_changed(Some(repeated)),
        "a newly relevant caster must refresh"
    );
    assert!(scene.set_visible(caster, false));
    assert!(visibility.sync(&scene)?);
    let vacated = key(&visibility, Some(blocked), glam::Mat4::IDENTITY, 1)?;
    assert!(
        vacated.spatial_changed(Some(blocked)),
        "old bounds restore vacated shadows"
    );
    assert!(
        key(&visibility, Some(repeated), glam::Mat4::IDENTITY, 1)?.spatial_changed(Some(repeated)),
        "missed revisions fail to a full refresh"
    );
    assert!(
        key(&visibility, Some(vacated), glam::Mat4::IDENTITY, 2)?.spatial_changed(Some(vacated)),
        "source changes invalidate"
    );
    assert!(
        key(
            &visibility,
            Some(vacated),
            glam::Mat4::from_translation(glam::Vec3::X),
            1
        )?
        .spatial_changed(Some(vacated)),
        "moving receivers invalidate"
    );
    Ok(())
}

// New shared UV-cache dependency path must match uncached anchor visibility
// for distant movement, entry, exit and removal. One opaque triangle and one
// ultraviolet fixture add milliseconds, without models, map baking or a GPU.
#[test]
fn ultraviolet_receiver_dependencies_preserve_full_refresh_visibility() -> Result<(), String> {
    use crate::engine::{
        level::LevelDef,
        lighting::{
            LevelLighting,
            transport::TransportScene,
            ultraviolet::{BlacklightReceiverCache, BlacklightSet, BlacklightVisibility},
        },
        render::common::dynamic_visibility::DynamicVisibility,
        spatial::Aabb,
    };
    let level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"uv_dependency","name":"UV dependency",
        "spawn":{"x":0,"z":0},"rooms":[{"x":-2,"z":-2,"width":4,"depth":4,"height":3}],
        "ceiling_lights":[{"id":"uv","fixture":"core:pool_light_round","x":0,"z":0,"y":2.5,"brightness":0,"ultraviolet":1}]}"#)
        .map_err(|error| error.to_string())?;
    let mut lighting = LevelLighting::bake(&level);
    let sources = BlacklightSet::from_level(&level, &lighting);
    let scene = TransportScene::new(Vec::new(), Vec::new()).ok_or("empty transport refused")?;
    let bounds = Aabb {
        min: [-0.1, 0.0, -0.1],
        max: [0.1, 0.2, 0.1],
    };
    let mut model = triangle();
    for (vertex, position) in
        model
            .vertices
            .iter_mut()
            .zip([[-1.0, 0.0, -1.0], [1.0, 0.0, -1.0], [0.0, 0.0, 1.0]])
    {
        vertex.pos = position;
    }
    let mut dynamic = DynamicScene::new();
    let mesh = dynamic
        .register_model("UV blocker", &model, Vec::new(), &[])
        .ok_or("mesh refused")?;
    let caster = dynamic
        .spawn_registered(mesh, [10.0, 1.0, 0.0], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("caster refused")?;
    let mut visibility = DynamicVisibility::new();
    let mut cache = BlacklightReceiverCache::default();
    let mut first = None;
    for (position, blocked) in [
        ([10.0, 1.0, 0.0], false),
        ([-10.0, 1.0, 0.0], false),
        ([0.0, 1.0, 0.0], true),
        ([10.0, 1.0, 0.0], false),
    ] {
        let _moved = dynamic.set_transform(caster, position, 0.0, 1.0);
        assert!(visibility.sync(&dynamic)?);
        let context = BlacklightVisibility {
            sources: &sources,
            scene: &scene,
            dynamic: Some(&visibility),
        };
        let sampled = cache.sample(Some(context), bounds, glam::Mat4::IDENTITY, None);
        assert_eq!(
            sampled,
            context.receiver(bounds, glam::Mat4::IDENTITY, None)
        );
        if let Some(clear) = first {
            if blocked {
                assert_ne!(sampled, clear, "entering blocker must shade UV anchors");
            } else {
                assert_eq!(
                    sampled, clear,
                    "off-path motion and exit preserve clear anchors"
                );
            }
        } else {
            first = Some(sampled);
        }
    }
    verify_disabled_uv_restore(
        &mut cache,
        &mut lighting,
        &sources,
        &scene,
        (&mut dynamic, &mut visibility, caster),
        bounds,
    )?;
    assert!(dynamic.despawn(caster));
    assert!(visibility.sync(&dynamic)?);
    let context = BlacklightVisibility {
        sources: &sources,
        scene: &scene,
        dynamic: Some(&visibility),
    };
    assert_eq!(
        cache.sample(Some(context), bounds, glam::Mat4::IDENTITY, None),
        context.receiver(bounds, glam::Mat4::IDENTITY, None)
    );
    Ok(())
}

// Extend the existing triangle fixture with disabled-state movement and first enable.
fn verify_disabled_uv_restore(
    cache: &mut crate::engine::lighting::ultraviolet::BlacklightReceiverCache,
    lighting: &mut crate::engine::lighting::LevelLighting,
    sources: &crate::engine::lighting::ultraviolet::BlacklightSet,
    scene: &crate::engine::lighting::transport::TransportScene,
    moving: (
        &mut DynamicScene,
        &mut crate::engine::render::common::dynamic_visibility::DynamicVisibility,
        super::DynamicId,
    ),
    bounds: crate::engine::spatial::Aabb,
) -> Result<(), String> {
    use crate::engine::lighting::ultraviolet::BlacklightVisibility;
    let (dynamic, visibility, caster) = moving;
    // Disabled UV may move both receiver and blocker without tracing. The
    // same existing tiny fixture protects first-enable freshness after history loss.
    let mut environment = crate::engine::render::wgpu::world::EnvironmentUniform::new(
        [1.0; 3],
        false,
        crate::engine::render::common::atmosphere::FogState::SHIPPED,
    );
    assert!(lighting.set_light_enabled(0, false));
    environment = environment.with_blacklights(sources, Some(lighting));
    assert!(!environment.has_active_blacklights());
    let samples = cache.samples();
    for offset in [0.1, 0.2, 0.3] {
        assert!(dynamic.set_transform(caster, [offset, 1.0, 0.0], 0.0, 1.0));
        assert!(visibility.sync(dynamic)?);
        let context = BlacklightVisibility {
            sources,
            scene,
            dynamic: Some(visibility),
        };
        assert_eq!(
            cache.sample(
                environment.has_active_blacklights().then_some(context),
                bounds,
                glam::Mat4::from_translation(glam::Vec3::new(offset, 0.0, 0.0)),
                None
            ),
            crate::engine::lighting::ultraviolet::BlacklightReceiver::ZERO
        );
    }
    assert_eq!(
        cache.samples(),
        samples,
        "disabled excitation executes no receiver rays"
    );
    assert!(lighting.set_light_enabled(0, true));
    environment = environment.with_blacklights(sources, Some(lighting));
    assert!(environment.has_active_blacklights());
    let context = BlacklightVisibility {
        sources,
        scene,
        dynamic: Some(visibility),
    };
    let transform = glam::Mat4::from_translation(glam::Vec3::new(0.3, 0.0, 0.0));
    assert_eq!(
        cache.sample(
            environment.has_active_blacklights().then_some(context),
            bounds,
            transform,
            None
        ),
        context.receiver(bounds, transform, None)
    );
    assert_eq!(
        cache.samples(),
        samples.saturating_add(1),
        "first enabled frame samples the latest dependencies"
    );
    assert!(
        !lighting
            .lights()
            .first()
            .ok_or("missing UV light")?
            .is_active(),
        "zero visible energy is not active visible lighting"
    );
    assert!(
        environment.has_active_blacklights(),
        "enabled UV survives zero visible brightness"
    );
    Ok(())
}

fn batch_lighting_fixture() -> Result<
    (
        crate::engine::level::LevelDef,
        crate::engine::lighting::LevelLighting,
        crate::engine::lighting::probes::ProbeField,
    ),
    String,
> {
    use crate::engine::{
        level::LevelDef,
        lighting::{
            LevelLighting,
            lightmap::LightmapTexel,
            probes::{ProbeDirectField, ProbeField, ProbeSample},
        },
    };
    let level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"batch","name":"Batch","spawn":{"x":0,"z":0},"rooms":[{"x":-4,"z":-4,"width":8,"depth":8,"height":4}],"water":[{"x":-2,"z":-2,"width":4,"depth":4,"surface_y":0.5,"bottom_y":0,"material":"core:water_pool_01"}],"ceiling_lights":[{"id":"lamp","fixture":"core:pool_light_round","x":0,"z":0,"y":3,"switchable":true}]}"#).map_err(|error| error.to_string())?;
    let lighting = LevelLighting::bake(&level);
    let field = ProbeField {
        min: [-2.0, 0.0, -2.0],
        cell_m: 2.0,
        dims: [2; 3],
        probes: vec![
            ProbeSample {
                irradiance: [0.3; 3],
                direction: [0.0; 3],
                axis: [0.5; 2],
                room: 0
            };
            8
        ],
        local_direct: Some(ProbeDirectField {
            light_indices: vec![0],
            probes: vec![LightmapTexel::default(); 8],
        }),
        switchable_indirect: Vec::new(),
    };
    Ok((level, lighting, field))
}

fn assert_live_placement(object: &super::DynamicObject) {
    use glam::{Mat4, Vec3};
    let spin = super::spin_matrix(Vec3::from(object.spin_axis()), object.spin_degrees());
    let expected = Mat4::from_translation(Vec3::from(object.translation()))
        .mul_mat4(&Mat4::from_quat(object.base_rotation()).mul_mat4(&spin))
        .mul_mat4(&Mat4::from_scale(Vec3::splat(object.scale())));
    assert_eq!(
        object.transform().to_cols_array().map(f32::to_bits),
        expected.to_cols_array().map(f32::to_bits),
        "pose mutation must immediately replace the shared placement"
    );
    assert_eq!(
        object.world_bounds(),
        crate::engine::render::common::props::transform_bounds(&object.mesh().bounds, &expected),
        "visibility bounds follow the same current placement"
    );
    assert_eq!(
        object.centre(),
        expected.transform_point3(Vec3::from(object.mesh().centre)),
        "receiver center follows the same current placement"
    );
}

fn apply_batch_lifecycle_step(
    scene: &mut DynamicScene,
    lighting: &mut crate::engine::lighting::LevelLighting,
    visibility: &mut crate::engine::render::common::dynamic_visibility::DynamicVisibility,
    primary: super::DynamicId,
    removed: super::DynamicId,
    mut revision: u64,
    step: u8,
) -> Result<u64, String> {
    match step {
        1 => {
            assert!(scene.set_transform(primary, [0.2, 0.4, 0.1], 37.0, 0.3));
        }
        2 => {
            assert!(scene.set_albedo_tint(primary, [0.5; 3]));
            assert!(scene.set_emission_scale(primary, 0.5));
        }
        3 => {
            assert!(scene.set_visible(primary, false));
        }
        4 => {
            assert!(scene.set_visible(primary, true));
            assert!(scene.set_pose(
                primary,
                [0.3, 0.2, -0.1],
                glam::Quat::from_rotation_z(0.4).to_array()
            ));
        }
        5 => {
            assert!(lighting.set_light_enabled(0, false));
            scene.retain_static_visibility_on_source_change(revision, revision.saturating_add(1));
            revision = revision.saturating_add(1);
        }
        6 => {
            assert!(scene.set_transform(removed, [10.0, 0.0, 0.0], 0.0, 0.2));
            assert!(visibility.sync(scene)?);
            assert!(scene.set_transform(removed, [-10.0, 0.0, 0.0], 0.0, 0.2));
            assert!(visibility.sync(scene)?);
            assert!(scene.despawn(removed));
        }
        7 => {
            scene
                .objects
                .iter_mut()
                .find(|object| object.id() == primary)
                .ok_or("missing primary")?
                .spin_degrees_per_second = 30.0;
        }
        8 => {
            scene
                .objects
                .iter_mut()
                .find(|object| object.id() == primary)
                .ok_or("missing primary")?
                .float = Some(super::FloatMotion {
                anchor: glam::Vec3::ZERO,
                dry_y: 0.4,
                draft: 0.1,
                bob_amplitude: 0.1,
                bob_rate: 0.3,
                heel_amplitude: 10.0,
                heel_rate: 0.5,
                phase: 0.4,
            });
            let _moved = scene.update_floats(1.5);
        }
        9 => {
            assert!(lighting.set_light_enabled(0, true));
            scene.retain_static_visibility_on_source_change(revision, revision.saturating_add(1));
            revision = revision.saturating_add(1);
        }
        _ => {}
    }
    Ok(revision)
}

// Protects batch preparation against stale poses, visual-only edits, switches,
// suspension, missed history and removal. Nine single triangles and eight
// probes exercise worker sharing and compare every HDR anchor with a full
// recalculation; no assets, GPU or map bake, under 100 KiB of fixture data.
#[test]
fn shared_lighting_batch_matches_full_refresh_through_lifecycle() -> Result<(), String> {
    use crate::engine::render::common::{
        dynamic_visibility::DynamicVisibility,
        light_transport::{EntityVisibility, entity_spatial_lighting_cached},
    };
    let (level, mut lighting, field) = batch_lighting_fixture()?;
    let mut scene = DynamicScene::new();
    let mesh = scene
        .register_model("batch-triangle", &triangle(), Vec::new(), &[])
        .ok_or("mesh refused")?;
    let mut ids = Vec::new();
    for index in 0..9u16 {
        ids.push(
            scene
                .spawn_registered(
                    mesh,
                    [f32::from(index).mul_add(0.1, -0.5), 0.3, 0.0],
                    SpawnOrientation::YAW_ONLY,
                    0.0,
                    0.2,
                )
                .ok_or("receiver refused")?,
        );
    }
    let primary = *ids.first().ok_or("missing primary")?;
    let removed = *ids.get(1).ok_or("missing removable")?;
    scene.water = super::WaterVolumes::from_level(&level);
    let mut visibility = DynamicVisibility::default();
    let mut revision = 1u64;
    for step in 0_u8..10 {
        revision = apply_batch_lifecycle_step(
            &mut scene,
            &mut lighting,
            &mut visibility,
            primary,
            removed,
            revision,
            step,
        )?;
        let _update = scene.update_with_visibility_and_lighting_revision(
            1.0 / 60.0,
            Some(&lighting),
            Some(&field),
            None,
            Some(&mut visibility),
            revision,
        )?;
        for object in scene.objects().iter().filter(|object| object.visible()) {
            assert_live_placement(object);
            let full = entity_spatial_lighting_cached(
                &lighting,
                Some(&field),
                object.mesh().bounds,
                object.transform(),
                None,
                EntityVisibility {
                    dynamic: Some(&visibility),
                    receiver: Some(object.id()),
                },
                None,
            );
            assert_eq!(
                object.spatial_lighting(),
                full.as_deref(),
                "step {step}: shared batch must match uncached anchors"
            );
        }
    }
    scene.clear();
    let _update = scene.update_with_visibility_and_lighting_revision(
        0.0,
        Some(&lighting),
        Some(&field),
        None,
        Some(&mut visibility),
        revision,
    )?;
    assert_eq!(visibility.stats().casters, 0, "reset releases every caster");
    Ok(())
}

/// Protects the newly indexed pose-event boundary, beyond mesh admission:
/// repeated transforms coalesce from the first pose, settled/hidden bodies
/// stay quiet, and clear/despawn retire the same key without allocation growth.
/// One reused triangle and one object; no GPU, physics or map bake.
#[test]
fn water_pose_events_coalesce_retire_and_reuse_their_bounded_allocation() -> Result<(), String> {
    let mut scene = DynamicScene::new();
    scene.enable_water_interactions(true);
    let mesh = scene
        .register_model("water:triangle", &triangle(), Vec::new(), &[])
        .ok_or("triangle refused")?;
    let id = scene
        .spawn_registered(mesh, [0.0; 3], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("object refused")?;
    let original = scene.get(id).ok_or("object missing")?.world_bounds();
    assert_eq!(scene.water_motion.capacity(), 0);
    assert_eq!(scene.water_motion_index.capacity(), 0);
    assert!(scene.set_pose(id, [0.0, 0.001, 0.0], [0.0, 0.0, 0.0, 1.0]));
    let allocation = (
        scene.water_motion.capacity(),
        scene.water_motion_index.capacity(),
    );
    for index in 2_u16..1024 {
        assert!(scene.set_pose(
            id,
            [0.0, f32::from(index) * 0.001, 0.0],
            [0.0, 0.0, 0.0, 1.0]
        ));
    }
    let final_bounds = scene.get(id).ok_or("object missing")?.world_bounds();
    let events: Vec<_> = scene.drain_water_motion().collect();
    assert_eq!(events.len(), 1);
    let coalesced = events.first().ok_or("event missing")?;
    assert_eq!(
        coalesced.previous, original,
        "the earliest crossing pose survives coalescing"
    );
    assert_eq!(coalesced.current, Some(final_bounds));
    assert_eq!(
        (
            scene.water_motion.capacity(),
            scene.water_motion_index.capacity()
        ),
        allocation,
        "repeated motion never expands either event allocation"
    );
    let final_position = scene.get(id).ok_or("object missing")?.translation();
    assert!(scene.set_pose(id, final_position, [0.0, 0.0, 0.0, 1.0]));
    assert_eq!(
        scene.drain_water_motion().count(),
        0,
        "a stationary pose has no event"
    );
    assert!(scene.set_visible(id, false));
    assert!(
        scene
            .drain_water_motion()
            .all(|event| event.current.is_none())
    );
    assert!(scene.set_pose(id, [0.0, 0.1, 0.0], [0.0, 0.0, 0.0, 1.0]));
    assert_eq!(
        scene.drain_water_motion().count(),
        0,
        "hidden subjects cannot disturb water"
    );
    assert!(scene.set_visible(id, true));
    assert!(scene.set_pose(id, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]));
    scene.clear();
    let retired: Vec<_> = scene.drain_water_motion().collect();
    assert_eq!(retired.len(), 1);
    assert!(
        retired.first().is_some_and(|event| event.current.is_none()),
        "clear overrides pending motion with retirement"
    );
    let replacement = scene
        .spawn_registered(mesh, [0.0; 3], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("replacement refused")?;
    assert!(scene.set_pose(replacement, [0.0, -0.1, 0.0], [0.0, 0.0, 0.0, 1.0]));
    assert!(scene.despawn(replacement));
    assert!(
        scene
            .drain_water_motion()
            .all(|event| event.current.is_none())
    );
    Ok(())
}

// Unlike receiver lifecycle coverage, this one-triangle fixture checks exact
// blended transmission, shared-mesh self exclusion and failed pose rollback
// directly, without assets, GPU, or map baking.
#[test]
fn item45_exact_blend_through_shadow_sync_lifecycle() -> Result<(), String> {
    use crate::engine::render::common::dynamic_visibility::DynamicVisibility;

    let mut scene = DynamicScene::new();
    let mesh = scene
        .register_model(
            "half-transparent",
            &triangle(),
            Vec::new(),
            &[MaterialAlpha::blend(0.5)],
        )
        .ok_or("model refused")?;
    let (from, to) = ([0.125, 0.25, -1.0], [0.125, 0.25, 2.0]);
    let near = scene
        .spawn_registered(mesh, [0.0; 3], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("near caster refused")?;
    let far = scene
        .spawn_registered(mesh, [0.0, 0.0, 1.0], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("far caster refused")?;
    let mut visibility = DynamicVisibility::new();
    let expected = |vis: &DynamicVisibility, excluded, fraction: f32| {
        assert_eq!(
            vis.transmittance(from, to, excluded).to_bits(),
            fraction.to_bits()
        );
    };
    assert!(visibility.sync(&scene)?);
    assert!(!visibility.sync(&scene)?);
    expected(&visibility, None, 0.25);
    expected(&visibility, Some(near), 0.5);
    expected(&visibility, Some(far), 0.5);
    let initial = visibility.revision();

    let start_near = scene.get(near).ok_or("near missing")?.world_bounds();
    assert!(scene.set_transform(near, [5.0, 0.0, 0.0], 0.0, 1.0));
    let end_near = scene.get(near).ok_or("near missing")?.world_bounds();
    assert!(scene.set_transform(far, [0.0, 0.0, 1.0], 0.0, f32::MIN_POSITIVE));
    assert!(visibility.sync(&scene).is_err());
    assert_eq!(visibility.revision(), initial);
    expected(&visibility, None, 0.25);
    assert!(scene.set_transform(far, [0.0, 0.0, 1.0], 0.0, 1.0));
    assert!(visibility.sync(&scene)?);
    assert_eq!(
        visibility.changed_regions_since(initial),
        Some([start_near, end_near].as_slice()),
    );
    expected(&visibility, None, 0.5);
    expected(&visibility, Some(far), 1.0);

    let moved = visibility.revision();
    let start_far = scene.get(far).ok_or("far missing")?.world_bounds();
    assert!(scene.despawn(far));
    assert!(visibility.sync(&scene)?);
    assert_eq!(
        visibility.changed_regions_since(moved),
        Some([start_far].as_slice())
    );
    expected(&visibility, None, 1.0);
    assert_eq!(visibility.stats().meshes, 1);
    assert!(scene.despawn(near));
    assert!(visibility.sync(&scene)?);
    assert_eq!(visibility.stats().meshes, 0);
    Ok(())
}

fn assert_rejected_caster_publication(
    visibility: &mut crate::engine::render::common::dynamic_visibility::DynamicVisibility,
    scene: &DynamicScene,
    excluded: super::DynamicId,
    changes_from: u64,
) {
    let (from, to) = ([0.125, 0.25, -1.0], [0.125, 0.25, 2.0]);
    let snapshot = |vis: &crate::engine::render::common::dynamic_visibility::DynamicVisibility| {
        let stats = vis.stats();
        (
            vis.revision(),
            vis.changed_bounds_since(changes_from),
            vis.changed_regions_since(changes_from).map(<[_]>::to_vec),
            [None, Some(excluded)].map(|id| vis.transmittance(from, to, id).to_bits()),
            [
                stats.casters,
                stats.meshes,
                stats.triangles,
                stats.model_builds,
            ],
            stats.preparation_millis.to_bits(),
        )
    };
    let before = snapshot(visibility);
    assert!(
        visibility.sync(scene).is_err(),
        "a visible caster with an invalid inverse must reject the update"
    );
    assert_eq!(snapshot(visibility), before, "failed sync published state");
}

// Protects transactional membership publication when a valid new mesh precedes
// an invalid caster, and when visibility changes do not bump the scene revision.
// Two triangle meshes cover rejected updates and successful recovery, including
// ordered exact bounds and reuse of hidden geometry, with no assets or bake.
#[test]
fn rejected_caster_membership_leaves_last_publication_intact() -> Result<(), String> {
    use crate::engine::render::common::dynamic_visibility::DynamicVisibility;

    let mut scene = DynamicScene::new();
    let glass = scene
        .register_model(
            "glass",
            &triangle(),
            Vec::new(),
            &[MaterialAlpha::blend(0.5)],
        )
        .ok_or("glass refused")?;
    let other = scene
        .register_model("other", &triangle(), Vec::new(), &[])
        .ok_or("other mesh refused")?;
    let mut spawn = |mesh, location| {
        scene
            .spawn_registered(mesh, location, SpawnOrientation::YAW_ONLY, 0.0, 1.0)
            .ok_or("caster refused")
    };
    let near = spawn(glass, [0.0; 3])?;
    let far_at = [0.0, 0.0, 1.0];
    let far = spawn(glass, far_at)?;
    let mut visibility = DynamicVisibility::new();
    let before_first = visibility.revision();
    assert!(visibility.sync(&scene)?);
    let before_admission = visibility.revision();

    let mut spawn_other = |location| {
        scene
            .spawn_registered(other, location, SpawnOrientation::YAW_ONLY, 0.0, 1.0)
            .ok_or("new caster refused")
    };
    let first = spawn_other([4.0, 0.0, 0.0])?;
    let second_at = [5.0, 0.0, 0.0];
    let second = spawn_other(second_at)?;
    assert!(scene.set_transform(second, second_at, 0.0, f32::MIN_POSITIVE));
    assert_rejected_caster_publication(&mut visibility, &scene, near, before_first);
    assert!(scene.set_transform(second, second_at, 0.0, 1.0));
    assert!(visibility.sync(&scene)?);
    let bounds = |current: &DynamicScene, id| {
        current
            .get(id)
            .map(super::DynamicObject::world_bounds)
            .ok_or("missing caster")
    };
    let admitted = [bounds(&scene, first)?, bounds(&scene, second)?];
    assert_eq!(
        visibility.changed_regions_since(before_admission),
        Some(admitted.as_slice())
    );
    assert_eq!(visibility.stats().model_builds, 2, "one build per mesh");
    let before_hide = visibility.revision();

    assert!(scene.set_visible(near, false));
    assert!(scene.set_transform(far, far_at, 0.0, f32::MIN_POSITIVE));
    assert_rejected_caster_publication(&mut visibility, &scene, near, before_admission);
    assert!(scene.set_transform(far, far_at, 0.0, 1.0));
    assert!(visibility.sync(&scene)?);
    let near_bounds = bounds(&scene, near)?;
    assert_eq!(
        visibility.changed_regions_since(before_hide),
        Some([near_bounds].as_slice())
    );
    let before_restore = visibility.revision();

    let far_before = bounds(&scene, far)?;
    assert!(scene.set_transform(far, [5.0, 0.0, 1.0], 0.0, 1.0));
    assert!(scene.set_transform(near, [0.0; 3], 0.0, f32::MIN_POSITIVE));
    assert!(scene.set_visible(near, true));
    assert_rejected_caster_publication(&mut visibility, &scene, far, before_hide);
    assert!(scene.set_transform(near, [0.0; 3], 0.0, 1.0));
    assert!(visibility.sync(&scene)?);
    let far_after = bounds(&scene, far)?;
    let restored = [far_before, near_bounds, far_after];
    assert_eq!(
        visibility.changed_regions_since(before_restore),
        Some(restored.as_slice())
    );
    assert_eq!(
        visibility.changed_bounds_since(before_restore),
        Some(far_before.union(&near_bounds).union(&far_after))
    );

    assert!(scene.set_visible(first, false));
    assert!(scene.set_visible(second, false));
    assert!(visibility.sync(&scene)?);
    assert_eq!(visibility.stats().meshes, 2, "hidden mesh stays resident");
    assert!(scene.set_visible(second, true));
    assert!(scene.set_visible(first, true));
    let hidden = visibility.revision();
    assert!(visibility.sync(&scene)?);
    assert_eq!(
        visibility.changed_regions_since(hidden),
        Some(admitted.as_slice()),
        "restore follows scene order, not the order of visibility calls"
    );
    assert_eq!(
        visibility.stats().model_builds,
        2,
        "restore does not build either mesh"
    );
    Ok(())
}

// A retained rigid object must restore its exact pose and visibility even if
// a non-physics writer moved or hid it after the last (unchanged) solver pose.
// One shared triangle exercises the wet motion queue without a map or GPU.
#[test]
fn physics_placement_respects_non_physics_mutation_and_exact_motion() -> Result<(), String> {
    let mut scene = DynamicScene::new();
    let mesh = scene
        .register_model("rigid:test", &triangle(), Vec::new(), &[])
        .ok_or("mesh refused")?;
    let id = scene
        .spawn_registered(mesh, [0.0; 3], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("object refused")?;
    scene.enable_water_interactions(true);
    let mut slot = 0;
    let rotation = [0.0, 0.0, 0.0, 1.0];
    let pose = [1.0, 0.0, 0.0];
    assert_eq!(
        scene.publish_visible_pose(id, &mut slot, pose, rotation),
        Some(true)
    );
    assert_eq!(scene.drain_water_motion().count(), 1);
    assert_eq!(
        scene.publish_visible_pose(id, &mut slot, pose, rotation),
        Some(true)
    );
    assert_eq!(scene.drain_water_motion().count(), 0);

    assert!(scene.set_transform(id, [2.0, 0.0, 0.0], 30.0, 1.0));
    assert!(scene.set_visible(id, false));
    assert_eq!(scene.drain_water_motion().count(), 1);
    assert_eq!(
        scene.publish_visible_pose(id, &mut slot, pose, rotation),
        Some(true)
    );
    assert_eq!(scene.drain_water_motion().count(), 1);
    let restored = scene.get(id).ok_or("object missing")?;
    assert!(restored.visible());
    assert_eq!(
        restored.translation().map(f32::to_bits),
        pose.map(f32::to_bits)
    );
    assert_eq!(restored.spin_degrees().to_bits(), 0.0_f32.to_bits());

    // Sub-epsilon motion is not an unchanged input.
    let tiny_pose = [1.0_f32.next_up(), 0.0, 0.0];
    assert_eq!(
        scene.publish_visible_pose(id, &mut slot, tiny_pose, rotation),
        Some(true)
    );
    let bits = scene
        .get(id)
        .ok_or("object missing")?
        .translation()
        .map(f32::to_bits);
    assert_eq!(bits, tiny_pose.map(f32::to_bits));
    assert!(scene.set_visible(id, false));
    assert_eq!(
        scene.publish_visible_pose(id, &mut slot, pose, [0.0; 4]),
        Some(false)
    );
    let after_invalid = scene.get(id).ok_or("object missing")?;
    assert!(
        after_invalid.visible(),
        "visibility does not depend on a valid pose"
    );
    assert_eq!(after_invalid.translation().map(f32::to_bits), bits);
    Ok(())
}

// A fracture or retirement can shift a survivor into an old slot and a new
// model into the survivor's slot. A stale hint must never update either.
#[test]
fn physics_placement_repairs_shifted_slots_without_addressing_replacements() -> Result<(), String> {
    let mut scene = DynamicScene::new();
    let mesh = scene
        .register_model("rigid:slots", &triangle(), Vec::new(), &[])
        .ok_or("mesh refused")?;
    let retired = scene
        .spawn_registered(mesh, [0.0; 3], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("first object refused")?;
    let survivor = scene
        .spawn_registered(mesh, [0.0; 3], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("survivor refused")?;
    let mut survivor_slot = 1;
    let rotation = [0.0, 0.0, 0.0, 1.0];
    assert_eq!(
        scene.publish_visible_pose(survivor, &mut survivor_slot, [3.0; 3], rotation),
        Some(true)
    );
    assert!(scene.despawn(retired));
    let replacement = scene
        .spawn_registered(mesh, [4.0; 3], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("replacement refused")?;
    assert_eq!(
        scene.publish_visible_pose(retired, &mut 0, [5.0; 3], rotation),
        None
    );
    assert_eq!(
        scene.publish_visible_pose(survivor, &mut survivor_slot, [6.0; 3], rotation),
        Some(true)
    );
    assert_eq!(survivor_slot, 0);
    assert_eq!(
        scene
            .get(survivor)
            .ok_or("survivor missing")?
            .translation()
            .map(f32::to_bits),
        [6.0_f32.to_bits(); 3]
    );
    assert_eq!(
        scene
            .get(replacement)
            .ok_or("replacement missing")?
            .translation()
            .map(f32::to_bits),
        [4.0_f32.to_bits(); 3]
    );
    Ok(())
}
