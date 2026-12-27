//! Compact semantic and scheduling checks, independent of GPU availability.

use glam::{Mat4, Vec3};

use crate::engine::level::LevelDef;
use crate::engine::lighting::FixturePlacement;
use crate::engine::lighting::clusters::Grid;
use crate::engine::lighting::shadows::{Budget, ShadowCache};
use crate::engine::lighting::sources::{Attachment, Emitter, LightId, LiveLight, Sources};
use crate::engine::quality::QualityLevel;
use crate::engine::spatial::{Aabb, DepthRange, Frustum};

#[test]
fn ultraviolet_visibility_survives_power_cycle_without_visible_energy() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"pigment","name":"Pigment",
        "spawn":{"x":1,"z":1},"rooms":[{"width":6,"depth":6,"height":3}],
        "ceiling_lights":[{"fixture":"core:pool_light_round","x":2,"z":2,
            "brightness":0,"ultraviolet":1.5,"enabled":false,"switchable":true}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    let mut sources = Sources::resolve(&level, &FixturePlacement::new(&level));
    for enabled in [true, false, true] {
        assert!(sources.set_enabled(0, enabled).is_some());
        let lamp = sources.lights.first().ok_or("missing lamp")?;
        assert!(!lamp.active());
        assert_eq!(lamp.casts(), enabled);
        assert_eq!(lamp.ultraviolet(), if enabled { 1.5 } else { 0.0 });
    }
    Ok(())
}

fn sources() -> Result<Sources, String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"light","name":"Light",
        "spawn":{"x":2,"z":2},"rooms":[{"width":8,"depth":8,"height":3}],
        "ceiling_lights":[
            {"fixture":"core:pool_light_wall","mount":"wall","x":2,"y":1.7,"z":0.2,
             "brightness":0.6,"switchable":true,"enabled":false},
            {"fixture":"home:ceiling_light_round","x":6,"z":6,"emission":1.0,"brightness":0}],
        "props":[{"model":"core:chair","x":3,"z":3,"rotation_degrees":30,"scale":2,
            "components":[{"component":"light","enabled":false,"switchable":true}],
            "lights":[{"shape":"line","length":1.5,"offset":[0,1,0],"rotation_degrees":15},
                      {"shape":"point","offset":[0,0,0],"enabled":false}]}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    Ok(Sources::resolve(&level, &FixturePlacement::new(&level)))
}

#[test]
fn bounced_albedo_covers_repeating_sheet_and_excludes_transparent_pixels() {
    use crate::engine::lighting::transport_surfaces::material_albedo;
    use crate::engine::materials::RawImage;
    let pixels = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 0],
        [0, 255, 0, 255],
    ]
    .repeat(1024)
    .into_flattened();
    let sheet = RawImage::new(64, 64, pixels);
    let [red, green, blue] = material_albedo([0.6, 0.9, 1.0], Some(&sheet));
    assert!(
        (red - 0.2).abs() < 1.0e-5 && (green - 0.6).abs() < 1.0e-5 && blue.abs() < 1.0e-5,
        "uneven spatial coverage or ignored alpha: {red} {green} {blue}"
    );
}

#[test]
fn controller_fans_out_without_powering_disabled_bulbs_or_emissive_only_faces() -> Result<(), String>
{
    let mut scene = sources()?;
    assert!(
        scene.lights.iter().all(|light| !light.active()),
        "initial states"
    );
    assert!(scene.set_enabled(0, true).is_some(), "fixture responds");
    assert!(
        scene.set_enabled(0, true).is_none(),
        "duplicate state is inert"
    );
    assert!(scene.set_enabled(2, true).is_some(), "owner responds");
    let [lower, upper, glow, line, off] = scene.lights.as_slice() else {
        return Err("incorrect aperture expansion".into());
    };
    assert!(
        lower.active() && upper.active() && line.active(),
        "powered apertures"
    );
    assert!(
        !glow.active() && !off.active(),
        "emission and disabled bulbs are independent"
    );
    assert_eq!(
        upper.id,
        LightId::Fixture {
            index: 0,
            aperture: 1
        },
        "index after expansion"
    );
    assert_eq!(
        line.id,
        LightId::Prop {
            index: 0,
            source: 0
        },
        "first prop source"
    );
    let (Emitter::Local(a), Emitter::Local(b), Emitter::Local(tube)) =
        (lower.emitter, upper.emitter, line.emitter)
    else {
        return Err("expected local emitters".into());
    };
    assert!(
        (a.source.intensity + b.source.intensity - 0.6).abs() < 1e-5,
        "conserve aperture power"
    );
    assert!(
        (b.source.y() - a.source.y() - 0.09).abs() < 1e-5,
        "preserve strip spacing"
    );
    assert!(
        (tube.source.y() - 2.0).abs() < 1e-5,
        "offset follows model scale"
    );
    assert!(
        (tube.u.length() - 1.5).abs() < 1e-5 && (tube.u.x + tube.u.z).abs() < 1e-5,
        "composed rotation and length"
    );
    Ok(())
}

#[test]
fn placed_bulbs_move_with_tilt_and_preserve_suspended_power() -> Result<(), String> {
    let mut scene = sources()?;
    assert!(scene.set_enabled(2, true).is_some());
    let turned = Mat4::from_rotation_translation(
        glam::Quat::from_euler(glam::EulerRot::YXZ, 60.0_f32.to_radians(), 0.0, 0.3),
        Vec3::new(12.0, 2.0, 5.0),
    );
    let movement = scene
        .place_prop(0, turned, true)?
        .ok_or("missing attached motion")?;
    assert!(!movement.switched && movement.bounds.min[0] < 3.0 && movement.bounds.max[0] > 12.0);
    let line = scene.lights.get(3).ok_or("missing line")?;
    let Emitter::Local(lamp) = line.emitter else {
        return Err("not a prop".into());
    };
    let expected = turned.transform_point3(Vec3::Y);
    assert!(Vec3::from_array(lamp.source.position).abs_diff_eq(expected, 1e-5));
    assert!(
        lamp.u.y.abs() < 1e-6 && lamp.u.z < -0.74,
        "horizontal with composed yaw"
    );
    assert!(scene.place_prop(0, turned, true)?.is_none());
    assert!(scene.place_prop(0, Mat4::NAN, true).is_err());
    assert!(
        scene
            .place_prop(0, turned, false)?
            .is_some_and(|motion| motion.switched)
    );
    assert!(!scene.lights.get(3).is_some_and(LiveLight::casts));
    assert!(scene.set_enabled(2, false).is_some());
    assert!(scene.place_prop(0, turned, true)?.is_some());
    assert!(!scene.lights.get(3).is_some_and(LiveLight::active));
    assert!(scene.set_enabled(2, true).is_some());
    assert!(scene.lights.get(3).is_some_and(LiveLight::active));
    assert!(!scene.lights.get(4).is_some_and(LiveLight::active));
    Ok(())
}

#[test]
fn attached_keys_survive_removal_without_reusing_retired_shadows() -> Result<(), String> {
    use crate::engine::lighting::{
        attached_lights::{DynamicLight, DynamicLightSet},
        flashlight::Flashlight,
        sources::Spotlight,
    };
    let mut lights = DynamicLightSet::new();
    let mut scene = sources()?;
    let fixed = scene.local_count();
    let beam = Flashlight {
        position: Vec3::ZERO,
        direction: Vec3::NEG_Z,
        color: [1.0; 3],
        intensity: 4.0,
        range: 12.0,
        inner_cos: 0.93,
        outer_cos: 0.81,
    };
    let attachment = |key: u8| DynamicLight {
        key: format!("glow:{key}"),
        position: Vec3::new(f32::from(key), 1.0, 0.0),
        radius: 1.0,
        color: [0.8, 0.1, 0.6],
        intensity: 0.3,
        enclosure: None,
    };
    for key in 0_u8..16 {
        assert!(lights.insert(attachment(key)), "attachment {key}");
    }
    let sync = |target: &mut Sources, attachments: &DynamicLightSet| {
        target.update_attachments(attachments.lights().iter(), Some(beam), Some(beam), 18)
    };
    assert!(
        sync(&mut scene, &lights)?.is_some_and(|m| m.switched),
        "initial membership"
    );
    assert!(sync(&mut scene, &lights)?.is_none(), "no redundant upload");
    let keys = |s: &Sources| {
        s.lights
            .iter()
            .skip(fixed)
            .map(|v| v.id)
            .collect::<Vec<_>>()
    };
    let previous = keys(&scene);
    assert_eq!(previous.len(), 18, "all attachments and both spotlights");
    assert!(
        previous.ends_with(&[
            LightId::Beam(Spotlight::Local),
            LightId::Beam(Spotlight::Peer)
        ]),
        "separate lights"
    );
    assert!(lights.remove("glow:0"), "retire first key");
    let _removed = sync(&mut scene, &lights)?;
    assert_eq!(
        previous.get(1..),
        Some(keys(&scene).as_slice()),
        "unrelated identities remain stable"
    );
    assert!(lights.insert(attachment(0)), "respawn key");
    let _respawn = sync(&mut scene, &lights)?;
    assert_ne!(
        previous.first(),
        keys(&scene).get(15),
        "new identity on respawn"
    );
    let mut moved = attachment(1);
    moved.position = Vec3::new(-4.0, 2.0, 0.0);
    assert!(lights.insert(moved), "move light");
    let bounds = sync(&mut scene, &lights)?.ok_or("missing change")?;
    assert!(
        !bounds.switched && bounds.bounds.min[0] <= -5.0 && bounds.bounds.max[0] >= 2.0,
        "old and new influence"
    );
    assert!(
        scene
            .update_attachments(lights.lights().iter(), Some(beam), Some(beam), 17)
            .is_err(),
        "reject inadequate admission"
    );
    let first = lights.lights().first().ok_or("missing attachment")?;
    let duplicate = [first, first].into_iter();
    assert!(scene.update_attachments(duplicate, None, None, 18).is_err());
    let extra = attachment(41);
    let invalid = Some(Flashlight {
        range: f32::NAN,
        ..beam
    });
    let malformed = scene.update_attachments(std::iter::once(&extra), invalid, None, 18);
    assert!(malformed.is_err());
    assert!(
        sync(&mut scene, &lights)?.is_none(),
        "refusal preserved active state"
    );
    Ok(())
}

#[test]
fn directional_cascades_are_stable_and_invalidate_in_light_space() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"rays","name":"Rays",
        "spawn":{"x":2,"z":2},"rooms":[{"width":8,"depth":8,"height":3}],
        "global_illuminators":[{"id":"sun","direction":[0,-1,0],"cast_shadows":true}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    let scene = Sources::resolve(&level, &FixturePlacement::new(&level));
    let mut cache = ShadowCache::new(Budget::new(QualityLevel::High, scene.lights.len(), 256));
    let frustum = Frustum::from_view_projection(&Mat4::IDENTITY, DepthRange::NegativeOneToOne);
    let origin = Vec3::ZERO;
    cache.prepare(&scene.lights, origin, &frustum);
    let dirty = |shadows: &ShadowCache| shadows.updates.first().map_or(0, |change| change.mask);
    assert_eq!(dirty(&cache), 0b11_1111, "near, middle and far coverage");
    cache.prepare(&scene.lights, Vec3::new(0.4, 0.6, -0.9), &frustum);
    assert_eq!(dirty(&cache), 0, "motion inside the snapped cell");
    for (distance, mask) in [
        (0.0, 0b11_1111),
        (2.0, 0b11_0101),
        (6.0, 0b11_0000),
        (12.0, 0b10_0000),
        (36.0, 0),
    ] {
        cache.invalidate(Some(&[Aabb::from_point([distance, 12.0, 0.0])]));
        cache.prepare(&scene.lights, origin, &frustum);
        assert_eq!(dirty(&cache), mask, "caster at {distance}");
    }
    let old = Aabb::from_point([2.0, 12.0, 0.0]);
    let new = Aabb::from_point([6.0, 12.0, 0.0]);
    cache.invalidate(Some(&[old]));
    cache.invalidate(Some(&[new]));
    cache.prepare(&scene.lights, origin, &frustum);
    let regions = cache
        .updates
        .first()
        .ok_or("missing bounded redraw")?
        .regions;
    assert_eq!(regions[0], Some(old), "vacated quadrant");
    assert_eq!(regions[4], Some(old.union(&new)), "both positions");
    cache.invalidate(None);
    cache.invalidate(Some(&[new]));
    cache.prepare(&scene.lights, origin, &frustum);
    assert_eq!(
        cache.updates.first().map(|update| update.regions),
        Some([None; 6])
    );
    cache.invalidate(Some(&[old]));
    cache.prepare(&scene.lights, Vec3::new(3.0, 0.0, 0.0), &frustum);
    assert_eq!(dirty(&cache), 0b11_1111, "new world footprint");
    assert_eq!(
        cache.updates.first().map(|update| update.regions),
        Some([None; 6])
    );
    Ok(())
}

#[test]
fn shadow_eviction_and_refresh_never_expose_stale_layers() -> Result<(), String> {
    let mut scene = sources()?;
    let _enabled = scene.set_enabled(0, true);
    let Some(template) = scene.lights.first().copied() else {
        return Err("missing aperture".into());
    };
    let mut lamps = Vec::new();
    for source in 0_u16..14 {
        let mut lamp = template;
        // Moving lights require full projections, so fourteen of them
        // must compete for twelve slots even with compact packing enabled.
        lamp.id = LightId::Attachment(u64::from(source));
        lamp.emitter = Emitter::Attachment(Attachment {
            position: Vec3::new(f32::from(source), 0.0, 0.0),
            color: [1.0; 3],
            intensity: 1.0,
            radius: 10.0,
            enclosure: None,
        });
        lamps.push(lamp);
    }
    let mut cache = ShadowCache::new(Budget::new(QualityLevel::Low, lamps.len(), 72));
    let frustum = Frustum::from_view_projection(&Mat4::IDENTITY, DepthRange::NegativeOneToOne);
    cache.prepare(&lamps, Vec3::ZERO, &frustum);
    assert_eq!(
        cache.assignments.iter().flatten().count(),
        12,
        "bounded capacity"
    );
    assert!(
        cache.assignments.last().is_some_and(Option::is_none),
        "far source initially uses fallback"
    );
    let eye = Vec3::new(13.0, 0.0, 0.0);
    cache.invalidate(None);
    let mut serviced = std::collections::BTreeSet::new();
    for _frame in 0_u32..4 {
        cache.prepare(&lamps, eye, &frustum);
        assert_eq!(cache.updates.len(), 3, "bounded background work");
        serviced.extend(cache.updates.iter().map(|record| record.resident.layer));
        assert_eq!(
            cache.assignments.iter().flatten().count(),
            serviced.len(),
            "dirty layers use fallback until rendered"
        );
    }
    assert_eq!(serviced.len(), 12, "no starvation");

    let mut next = ShadowCache::new(Budget::new(QualityLevel::High, lamps.len(), 256));
    assert!(!next.prefill(&lamps, eye, &frustum));
    next.invalidate(None);
    for frame in 1_u8..=7 {
        let complete = next.prefill(&lamps, eye, &frustum);
        assert_eq!(next.updates.len(), 2);
        assert_eq!(complete, frame == 7);
    }
    next.prepare(&lamps, eye, &frustum);
    assert!(
        next.updates.is_empty(),
        "no second cold start on publication"
    );
    assert_eq!(next.assignments.iter().flatten().count(), lamps.len());
    assert!(
        cache.assignments.last().is_some_and(Option::is_some),
        "nearest lamp acquired a clean slot"
    );
    Ok(())
}

#[test]
fn grid_allocates_even_the_last_partial_word_or_fails_before_publication() -> Result<(), String> {
    let grid = Grid::new(QualityLevel::High, 257, u64::MAX)?;
    assert_eq!(grid.words, 9, "bit for source 256");
    assert_eq!(
        grid.bytes,
        u64::from(grid.cells) * 36,
        "complete lists for every cell"
    );
    assert!(
        Grid::new(QualityLevel::High, 257, grid.bytes.saturating_sub(1)).is_err(),
        "no truncation"
    );
    assert!(
        Grid::new(QualityLevel::High, usize::MAX, u64::MAX).is_err(),
        "overflow guard"
    );
    Ok(())
}

#[test]
fn stable_residency_tracks_vacated_bounds_and_switches() -> Result<(), String> {
    let mut scene = sources()?;
    assert!(scene.set_enabled(0, true).is_some());
    let mut cache = ShadowCache::new(Budget::new(QualityLevel::High, scene.lights.len(), 256));
    let frustum = Frustum::from_view_projection(&Mat4::IDENTITY, DepthRange::NegativeOneToOne);
    cache.prepare(&scene.lights, Vec3::ZERO, &frustum);
    let layers = |c: &ShadowCache| {
        c.assignments
            .iter()
            .flatten()
            .map(|slot| slot.layer)
            .collect::<Vec<_>>()
    };
    let first = layers(&cache);
    assert_eq!(first.len(), 2, "both strips have coverage");
    for eye in [Vec3::X * 80.0, Vec3::X] {
        cache.prepare(&scene.lights, eye, &frustum);
        assert_eq!(layers(&cache), first, "camera move changed sampling");
        assert!(
            cache.updates.is_empty(),
            "camera move redrew a local shadow"
        );
    }
    cache.invalidate(Some(&[Aabb::from_point([99.0, 99.0, 99.0])]));
    cache.prepare(&scene.lights, Vec3::X, &frustum);
    assert!(cache.updates.is_empty(), "distant motion does not redraw");
    assert_eq!(
        layers(&cache),
        first,
        "local projections stay world anchored"
    );
    cache.invalidate(Some(&[
        Aabb::from_point([2.0, 1.0, 0.5]),
        Aabb::from_point([99.0, 99.0, 99.0]),
    ]));
    cache.prepare(&scene.lights, Vec3::X, &frustum);
    assert_eq!(cache.updates.len(), 2, "old occupancy must clear");
    assert!(scene.set_enabled(0, false).is_some());
    cache.prepare(&scene.lights, Vec3::X, &frustum);
    assert!(
        layers(&cache).is_empty(),
        "inactive sources must not sample the atlas"
    );
    assert!(scene.set_enabled(0, true).is_some());
    cache.prepare(&scene.lights, Vec3::X, &frustum);
    assert_eq!(layers(&cache), first);
    assert!(
        cache.updates.is_empty(),
        "a power cycle alone cannot move a caster"
    );
    assert!(scene.set_enabled(0, false).is_some());
    cache.prepare(&scene.lights, Vec3::X, &frustum);
    cache.invalidate(Some(&[Aabb::from_point([2.0, 1.0, 0.5])]));
    assert!(cache.prefill(&scene.lights, Vec3::X, &frustum));
    assert!(scene.set_enabled(0, true).is_some());
    cache.prepare(&scene.lights, Vec3::X, &frustum);
    assert_eq!(
        cache.updates.len(),
        2,
        "motion in the dark invalidates parked depth"
    );
    Ok(())
}

#[test]
fn compact_shadows_cannot_overrun_a_small_maps_camera_upload() -> Result<(), String> {
    let mut scene = sources()?;
    assert!(scene.set_enabled(0, true).is_some());
    // Two distant apertures leave room for three full-size moving lights.
    // The camera buffer was admitted for two fixed sources and two beams.
    let mut lamps = scene.lights.get(..2).ok_or("missing strips")?.to_vec();
    let template = *lamps.first().ok_or("missing light")?;
    for key in 0_u8..3 {
        let mut lamp = template;
        lamp.id = LightId::Attachment(u64::from(key));
        lamp.emitter = Emitter::Attachment(Attachment {
            position: Vec3::new(100.0, 1.0, f32::from(key)),
            color: [1.0; 3],
            intensity: 1.0,
            radius: 2.0,
            enclosure: None,
        });
        lamps.push(lamp);
    }
    let eye = Vec3::X * 100.0;
    let view = Frustum::from_view_projection(&Mat4::IDENTITY, DepthRange::NegativeOneToOne);
    let budget = Budget::new(QualityLevel::High, 4, 256);
    let mut cache = ShadowCache::new(budget);
    cache.prepare(&lamps, eye, &view);
    cache.invalidate(None);
    cache.prepare(&lamps, eye, &view);
    let faces = cache
        .updates
        .iter()
        .map(|e| e.mask.count_ones())
        .sum::<u32>();
    assert!(
        faces <= budget.layers(),
        "upload would contain {faces} faces"
    );
    cache.prepare(&lamps, eye, &view);
    assert_eq!(cache.assignments.iter().flatten().count(), lamps.len());
    Ok(())
}

#[test]
fn packed_lights_share_the_budget_without_aliasing_or_changing_pitch() -> Result<(), String> {
    let mut scene = sources()?;
    let _enabled = scene.set_enabled(0, true);
    let template = *scene.lights.first().ok_or("missing aperture")?;
    let lamps = (0_u16..18)
        .map(|index| {
            let mut lamp = template;
            lamp.id = LightId::Prop {
                index: usize::from(index),
                source: 0,
            };
            if let Emitter::Local(local) = &mut lamp.emitter {
                local.source.position = [if index < 9 { 0.0 } else { 20.0 }, 0.0, 0.0];
                local.source.range = 2.0;
            }
            lamp
        })
        .collect::<Vec<_>>();
    let budget = Budget::new(QualityLevel::Low, lamps.len(), 72);
    let mut cache = ShadowCache::new(budget);
    let frustum = Frustum::from_view_projection(&Mat4::IDENTITY, DepthRange::NegativeOneToOne);
    let mut assignments = Vec::new();
    for eye in [Vec3::ZERO, Vec3::X * 20.0] {
        for _ in 0_u32..8 {
            cache.prepare(&lamps, eye, &frustum);
            let mut occupied = std::collections::BTreeSet::new();
            for entry in cache.assignments.iter().flatten() {
                let count = if entry.projection.edge == budget.edge {
                    6
                } else {
                    2
                };
                for layer in entry.layer..entry.layer.saturating_add(count) {
                    assert!(
                        layer < budget.layers() && occupied.insert(layer),
                        "layer {layer}"
                    );
                }
            }
        }
        let current: Vec<_> = cache
            .assignments
            .iter()
            .flatten()
            .map(|s| (s.layer, s.projection.edge))
            .collect();
        assert_eq!(current.len(), 18);
        assert_eq!(
            current
                .iter()
                .filter(|(_, edge)| *edge == budget.edge)
                .count(),
            9
        );
        if !assignments.is_empty() {
            assert_eq!(assignments, current, "projection changed on approach");
        }
        assignments = current;
        assert!(
            cache.updates.is_empty(),
            "stable full and compact assignments"
        );
        cache.invalidate(Some(&[Aabb::from_point([20.0 - eye.x, 0.0, 1.0])]));
        cache.prepare(&lamps, eye, &frustum);
        assert_eq!(
            cache.updates.len(),
            9,
            "nine dirty faces fit in three cubes"
        );
        assert_eq!(cache.assignments.iter().flatten().count(), lamps.len());
        assert!(
            cache
                .updates
                .iter()
                .all(|entry| entry.mask == 0b01_0000 && !entry.replaces_layer(4)),
            "a +Z blocker must leave the -Z tile intact"
        );
    }
    Ok(())
}
