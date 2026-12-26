//! Door meshes and portable models must fit together within the object budget.
//! Eighteen untextured single triangles exercise real admission, shared meshes,
//! stable handles and eviction. Aggregate/overflow checks use lengths only.
//! No assets, GPU, physics simulation or map bake; a few KiB and milliseconds.

use std::sync::Arc;

use crate::engine::gltf::PropModel;
use crate::engine::materials::MaterialAlpha;
use crate::engine::props::LoadedPropAsset;

use super::{
    DynamicScene, MAX_DYNAMIC_INDEX_COUNT, MAX_DYNAMIC_VERTEX_COUNT, SpawnOrientation,
    aggregate_geometry_admitted,
};

fn triangle() -> PropModel {
    crate::engine::tests::receiver_triangle(
        [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        None,
    )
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
    visibility: &mut crate::engine::render::common::dynamic_visibility::DynamicVisibility,
    primary: super::DynamicId,
    removed: super::DynamicId,
    step: u8,
) -> Result<(), String> {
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
            assert!(scene.set_transform(removed, [10.0, 0.0, 0.0], 0.0, 0.2));
            assert!(visibility.sync(scene)?);
            assert!(scene.set_transform(removed, [-10.0, 0.0, 0.0], 0.0, 0.2));
            assert!(visibility.sync(scene)?);
            assert!(scene.despawn(removed));
        }
        6 => {
            scene
                .objects
                .iter_mut()
                .find(|object| object.id() == primary)
                .ok_or("missing primary")?
                .spin_degrees_per_second = 30.0;
        }
        7 => {
            scene
                .objects
                .iter_mut()
                .find(|object| object.id() == primary)
                .ok_or("missing primary")?
                .float = Some(super::FloatMotion {
                prop_index: 0,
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
        _ => {}
    }
    Ok(())
}

#[test]
fn transform_and_visibility_follow_every_dynamic_lifecycle_change() -> Result<(), String> {
    use crate::engine::{level::LevelDef, render::common::dynamic_visibility::DynamicVisibility};
    let level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"batch","name":"Batch","spawn":{"x":0,"z":0},"rooms":[{"x":-4,"z":-4,"width":8,"depth":8,"height":4}],"water":[{"x":-2,"z":-2,"width":4,"depth":4,"surface_y":0.5,"bottom_y":0,"material":"core:water_pool_01"}],"ceiling_lights":[{"id":"lamp","fixture":"core:pool_light_round","x":0,"z":0,"y":3,"switchable":true}]}"#).map_err(|error| error.to_string())?;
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
    for step in 0_u8..8 {
        apply_batch_lifecycle_step(&mut scene, &mut visibility, primary, removed, step)?;
        let _update = scene.update(1.0 / 60.0);
        let old_visibility = visibility.revision();
        let old_tint = visibility.albedo_revision();
        let changed = visibility.sync(&scene)?;
        if step == 2 {
            assert_eq!(visibility.revision(), old_visibility);
            let mut instances = visibility.ray_instances();
            let first = instances.next().ok_or("tinted caster missing")?;
            assert_eq!(first.tint.map(f32::to_bits), [0.5_f32.to_bits(); 3]);
            assert_eq!(visibility.albedo_region_since(old_tint), Some(first.bounds));
            assert!(instances.all(|body| body.tint.map(f32::to_bits) == [1.0_f32.to_bits(); 3]));
        }
        assert_eq!(
            changed,
            step != 2,
            "only tint/emission changes leave caster geometry intact"
        );
        let visible = scene
            .objects()
            .iter()
            .filter(|object| object.visible())
            .count();
        assert_eq!(visibility.stats().casters, visible);
        for object in scene.objects().iter().filter(|object| object.visible()) {
            assert_live_placement(object);
        }
    }
    scene.clear();
    assert!(visibility.sync(&scene)?);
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
    let decoration = scene
        .spawn_registered(mesh, [0.0, 0.0, 0.5], SpawnOrientation::YAW_ONLY, 0.0, 1.0)
        .ok_or("decorative duplicate refused")?;
    scene
        .objects
        .last_mut()
        .ok_or("missing decoration")?
        .occludes = false;
    assert!(scene.get(decoration).ok_or("missing object")?.visible());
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
    assert_eq!(visibility.stats().casters, 0);
    assert!(scene.despawn(decoration));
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
