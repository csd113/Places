//! Probe GPU ABI and temporal coverage contracts.

use super::{PUBLISH, SCROLL, TRACE, VIEW_BYTES, WORLD_GRID};
use crate::engine::level::LevelDef;
use crate::engine::lighting::indirect::{Change, Field, MAX_UPDATES};
use crate::engine::quality::QualityLevel;
use crate::engine::spatial::{Aabb, DepthRange, Frustum};
use glam::{Mat4, Vec3};
use std::collections::BTreeSet;

#[test]
fn local_probe_footprints_follow_prop_size_and_leave_large_occluders_alone() {
    use crate::engine::lighting::indirect::small_receiver;
    let bounds = Aabb {
        min: [-0.1, 0.0, -0.1],
        max: [0.1, 0.4, 0.1],
    };
    assert!(small_receiver(bounds, 1.0));
    assert!(!small_receiver(bounds, 3.0));
    assert!(!small_receiver(Aabb::EMPTY, 1.0));
    assert!(!small_receiver(bounds, f32::NAN));
    assert!(!small_receiver(
        Aabb {
            min: [0.0; 3],
            max: [0.8, 2.0, 0.04],
        },
        1.0
    ));
}

#[test]
fn probe_kernels_and_update_uniform_match_the_host() -> Result<(), String> {
    use super::super::receivers;
    use wgpu::naga::{
        TypeInner,
        valid::{Capabilities, ValidationFlags, Validator},
    };
    for source in [
        TRACE,
        PUBLISH,
        WORLD_GRID,
        SCROLL,
        receivers::REFRESH,
        receivers::PRIMARY,
        receivers::REFINE,
        receivers::SUPPORT,
    ] {
        let module =
            wgpu::naga::front::wgsl::parse_str(source).map_err(|e| e.emit_to_string(source))?;
        let info = Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .map_err(|e| e.emit_to_string(source))?;
        let bindings: &[u32] = match source {
            receivers::REFRESH => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
            receivers::PRIMARY => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
            TRACE | receivers::REFINE | receivers::SUPPORT => {
                &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]
            }
            _ => &[],
        };
        if !bindings.is_empty() {
            let entry = info.get_entry_point(0);
            let used = module
                .global_variables
                .iter()
                .filter_map(|(handle, var)| {
                    let resource = var.binding.as_ref()?;
                    (!entry[handle].is_empty()).then_some((resource.group, resource.binding))
                })
                .collect::<BTreeSet<_>>();
            assert_eq!(used, bindings.iter().map(|&i| (0, i)).collect());
        }
        let extent = |name| {
            module.types.iter().find_map(|(_, ty)| {
                if let TypeInner::Struct { span, members: _ } = ty.inner
                    && ty.name.as_deref() == Some(name)
                {
                    Some(u64::from(span))
                } else {
                    None
                }
            })
        };
        assert_eq!(
            extent("ProbeView"),
            Some(VIEW_BYTES),
            "wrong per-view alignment"
        );
        if !bindings.is_empty() && source != TRACE {
            assert_eq!(extent("PathTile"), Some(receivers::SLOT_BYTES));
        }
        if source == TRACE {
            assert_eq!(
                extent("ProbeIntersections").map(|span| span.saturating_mul(4096)),
                Some(super::INTERSECTION_BYTES)
            );
        }
        if matches!(
            source,
            receivers::PRIMARY | receivers::REFINE | receivers::SUPPORT | receivers::REFRESH
        ) {
            // Naga includes one dynamic element in the structure span.
            assert_eq!(extent("Queue"), Some(receivers::HEADER.saturating_add(8)));
        }
        if source == receivers::REFRESH {
            assert_eq!(
                extent("Changes"),
                Some(u64::try_from(size_of::<super::Motion>()).map_err(|e| e.to_string())?)
            );
        }
        if source == TRACE || source == PUBLISH {
            let jobs = u64::try_from(MAX_UPDATES).map_err(|e| e.to_string())?;
            assert_eq!(
                extent("Updates"),
                Some(VIEW_BYTES.saturating_add(jobs.saturating_mul(16))),
                "wrong update capacity"
            );
        }
    }
    Ok(())
}

fn room_field(quality: QualityLevel) -> Result<Field, String> {
    let room = LevelDef::from_json(
        r#"{
         "schema":"places-level","format_version":1,"id":"probes","name":"Probes",
         "spawn":{"x":0,"z":0},"rooms":[{"x":-30,"z":-30,"width":60,"depth":60,"height":3}]
        }"#,
    )
    .map_err(|error| error.to_string())?;
    Ok(Field::new(quality, &room))
}

#[test]
fn fitting_volumes_retain_distant_samples_across_a_return_trip() -> Result<(), String> {
    let mut field = room_field(QualityLevel::High)?;
    let view = Frustum::from_view_projection(&Mat4::IDENTITY, DepthRange::NegativeOneToOne);
    for _frame in 0_u32..160 {
        field.schedule(Vec3::Y, &view);
    }
    let lower = field.lower;
    for x in [-24.0, 0.0, 24.0, 0.0, -24.0] {
        field.schedule(Vec3::new(x, 1.0, 0.0), &view);
        assert_eq!(field.lower, lower);
        assert!(field.jobs.iter().all(|job| job[3] & 2_i32 == 0_i32));
        for (range, pitch) in field
            .support
            .iter()
            .zip([field.profile.spacing[0], field.profile.spacing[2]])
        {
            let edge = 30.0 / pitch;
            assert!(range[0].x < -edge - 2.5 && range[1].x > edge + 1.6);
        }
    }
    Ok(())
}

#[test]
fn a_tall_room_uses_the_full_near_lattice_above_the_floor() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"atrium","name":"Atrium",
            "spawn":{"x":0,"z":0},"rooms":[{"x":-3,"z":-3,"width":6,"depth":6,"height":6.4}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let mut field = Field::new(QualityLevel::High, &level);
    let view = Frustum::from_view_projection(&Mat4::IDENTITY, DepthRange::NegativeOneToOne);
    field.schedule(Vec3::new(0.0, 1.6, 0.0), &view);
    assert_eq!(field.lower[0].y, 0_i32);
    assert!(
        field.support[0][0].y < -2.0 && field.support[0][1].y > 7.0,
        "preserve floor and ceiling samples"
    );
    assert!(
        field
            .jobs
            .iter()
            .any(|[_, y, _, flags]| *y == 5_i32 && flags & 1_i32 == 0_i32),
        "include upper surfaces"
    );
    field.schedule(Vec3::new(0.0, -100.0, 0.0), &view);
    assert!(field.support[0][1].y < 0.0, "moving upper edge");
    assert!(
        field.jobs.is_empty(),
        "free camera is well outside the playable volume"
    );
    Ok(())
}

#[test]
fn camera_jump_restarts_nearby_coverage_in_both_directions() -> Result<(), String> {
    let mut field = room_field(QualityLevel::Low)?;
    let view = Frustum::from_view_projection(&Mat4::IDENTITY, DepthRange::NegativeOneToOne);
    let a = Vec3::new(-14.0, 1.0, 0.0);
    let b = Vec3::new(14.0, 1.0, 0.0);
    for _frame in 0_u8..15 {
        field.schedule(a, &view);
    }
    let gradual = field.jobs.len();
    for target in [b, a] {
        field.schedule(target, &view);
        let fresh = field
            .jobs
            .iter()
            .filter(|[_, _, _, flags]| flags & 3_i32 == 2_i32)
            .count();
        assert!(
            fresh > gradual,
            "uninitialized near volume should take priority"
        );
    }
    Ok(())
}

#[test]
fn visible_distant_receivers_have_support_during_initial_coverage() -> Result<(), String> {
    let mut field = room_field(QualityLevel::Low)?;
    let view = Frustum::from_view_projection(
        &glam::camera::rh::proj::directx::perspective(
            60.0_f32.to_radians(),
            16.0 / 9.0,
            0.05,
            100.0,
        ),
        DepthRange::ZeroToOne,
    );
    // A level floor straight ahead reaches beyond the inner 12-cell grid.
    // It needs live outer samples without delaying foreground coverage.
    field.schedule(Vec3::ZERO, &view);
    assert!(
        field.jobs.iter().any(|[x, _, z, flags]| {
            flags & 1_i32 != 0_i32 && (-1_i32..=0_i32).contains(x) && *z <= -3_i32
        }),
        "no distant bounce in the initial frame"
    );
    assert!(
        field.jobs.iter().any(|[x, _, z, flags]| {
            flags & 1_i32 == 0_i32 && (-1_i32..=0_i32).contains(x) && (-2_i32..=0_i32).contains(z)
        }),
        "nearby receivers must also be seeded"
    );
    Ok(())
}

#[test]
fn first_view_has_whole_footprints_before_background_work_begins() -> Result<(), String> {
    let mut field = room_field(QualityLevel::High)?;
    let view = Frustum::from_view_projection(
        &glam::camera::rh::proj::directx::perspective(
            60.0_f32.to_radians(),
            16.0 / 9.0,
            0.05,
            100.0,
        ),
        DepthRange::ZeroToOne,
    );
    assert!(!field.initialized());
    field.prime(Vec3::ZERO, &view);
    assert!(field.initialized());
    let primed = field.jobs.iter().copied().collect::<BTreeSet<_>>();
    assert!(primed.len() > MAX_UPDATES);
    assert!(primed.len() < field.active);
    assert_eq!(primed.len(), field.jobs.len());
    for x in -1_i32..=0_i32 {
        for y in 0_i32..=1_i32 {
            for z in -17_i32..=-16_i32 {
                assert!(primed.contains(&[x, y, z, (0xff_ffff_i32 << 3_u32) | 4_i32]));
            }
        }
    }
    field.schedule(Vec3::ZERO, &view);
    assert!(field.jobs.len() <= MAX_UPDATES);
    assert!(field.jobs.iter().all(|[x, y, z, flags]| {
        let old = (0xff_ffff_i32 << 3_u32) | 4_i32 | (flags & 1_i32);
        !primed.contains(&[*x, *y, *z, old])
    }));
    Ok(())
}

#[test]
fn a_distant_switch_refreshes_the_source_before_its_halo() -> Result<(), String> {
    let mut field = room_field(QualityLevel::High)?;
    let view = Frustum::from_view_projection(
        &glam::camera::rh::proj::directx::perspective(
            60.0_f32.to_radians(),
            16.0 / 9.0,
            0.05,
            100.0,
        ),
        DepthRange::ZeroToOne,
    );
    for _frame in 0_u32..180 {
        field.schedule(Vec3::ZERO, &view);
    }
    let light = Aabb {
        min: [-9.0, -8.0, -22.0],
        max: [9.0, 10.0, -4.0],
    };
    field.changed(Some(light), Change::Power);
    // A second lamp on the circuit reaches the near edge of the view.
    let side = Aabb {
        min: [-18.0, -8.0, -11.0],
        max: [0.0, 10.0, 7.0],
    };
    field.changed(Some(side), Change::Power);
    field.schedule(Vec3::ZERO, &view);
    let [switched, phases] = field.switch_groups();
    assert_eq!(phases, 8);
    assert_eq!(usize::try_from(switched).ok(), Some(field.jobs.len()));
    for x in -5_i32..=-4_i32 {
        for y in 0_i32..=1_i32 {
            for z in -5_i32..=-4_i32 {
                assert!(
                    field.jobs.contains(&[x, y, z, 2_i32]),
                    "split the near footprint at {x} {y} {z}"
                );
            }
        }
    }
    for x in -1_i32..=0_i32 {
        for y in 0_i32..=1_i32 {
            for z in -11_i32..=-9_i32 {
                assert!(
                    field.jobs.contains(&[x, y, z, 2_i32]),
                    "missing switched cell at {x} {y} {z}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn a_caster_at_the_origin_reaches_both_sides_of_both_tori() -> Result<(), String> {
    let mut field = room_field(QualityLevel::Low)?;
    let view = Frustum::from_view_projection(&Mat4::IDENTITY, DepthRange::NegativeOneToOne);
    for _ in 0_u32..240 {
        field.schedule(Vec3::Y, &view);
    }
    field.changed(Some(Aabb::from_point([0.0; 3])), Change::Geometry);
    field.schedule(Vec3::Y, &view);
    let affected: BTreeSet<_> = field
        .jobs
        .iter()
        .filter(|job| job[3] & 4_i32 != 0_i32)
        .map(|&[x, y, z, flags]| (x, y, z, flags & 1_i32))
        .collect();
    // The 1.8 m radius touches one near layer. The 5.4 m radius
    // reaches both outer layers, including the far corners.
    let mut expected = BTreeSet::<(i32, i32, i32, i32)>::new();
    for z in -1_i32..=0_i32 {
        for x in -1_i32..=0_i32 {
            expected.extend([
                (x, 0_i32, z, 0_i32),
                (x, 0_i32, z, 1_i32),
                (x, 1_i32, z, 1_i32),
            ]);
        }
    }
    assert_eq!(affected, expected);

    let unknown = Aabb {
        min: [f32::NAN, 0.0, 0.0],
        max: [1.0; 3],
    };
    field.changed(Some(unknown), Change::Geometry);
    field.schedule(Vec3::Y, &view);
    assert!(
        field.jobs.len() > affected.len(),
        "invalid coverage must reach beyond the local caster"
    );
    assert!(
        field
            .jobs
            .iter()
            .all(|job| job[3] >> 3_u32 == 0xff_ffff_i32)
    );
    Ok(())
}

#[test]
fn a_burst_of_motion_coalesces_without_losing_vacated_coverage() -> Result<(), String> {
    let mut field = room_field(QualityLevel::High)?;
    let eye = Vec3::Y;
    let view = Frustum::from_view_projection(
        &glam::camera::rh::proj::directx::perspective(
            60.0_f32.to_radians(),
            16.0 / 9.0,
            0.05,
            100.0,
        ),
        DepthRange::ZeroToOne,
    );
    field.prime(eye, &view);
    for _ in 0_u32..80 {
        field.schedule(eye, &view);
    }
    // Several disjoint occupied regions, each small enough to leave the
    // probe origins outside the caster. Compare their union against a
    // sequence of ordinary, single-region requests.
    let positions = || {
        [-12.0, -22.0]
            .into_iter()
            .flat_map(|z| [-9.0, -3.0, 3.0, 9.0].map(|x| Aabb::from_point([x, 1.0, z])))
    };
    let record = |grid: &Field, visited: &mut std::collections::BTreeMap<_, i32>| {
        for &[x, y, z, flags] in &grid.jobs {
            if flags & 4_i32 != 0_i32 {
                *visited.entry((x, y, z, flags & 1_i32)).or_default() |= flags;
            }
        }
    };
    let mut expected = std::collections::BTreeMap::new();
    for area in positions() {
        field.changed(Some(area), Change::Geometry);
        field.schedule(eye, &view);
        record(&field, &mut expected);
    }
    assert!(expected.len() > 72, "exercise a multi-frame update");
    let mut serviced = std::collections::BTreeMap::new();
    for tick in 0_u32..3 {
        // Repeating only some changes must preserve both the age and
        // the dirty sectors of the regions that have been vacated.
        for area in positions().take(if tick == 0 { 8 } else { 4 }) {
            field.changed(Some(area), Change::Geometry);
        }
        field.schedule(eye, &view);
        record(&field, &mut serviced);
        if tick == 0 {
            assert!(!serviced.is_empty() && serviced.len() < expected.len());
        }
    }
    assert_eq!(serviced, expected);
    for _ in 0_u32..3 {
        field.schedule(eye, &view);
    }
    serviced.clear();
    record(&field, &mut serviced);
    assert!(serviced.is_empty(), "no stale work after settling");
    Ok(())
}

#[test]
fn continuous_motion_cannot_starve_a_vacated_region_behind_the_camera() -> Result<(), String> {
    let mut field = room_field(QualityLevel::High)?;
    let eye = Vec3::Y;
    let view = Frustum::from_view_projection(
        &glam::camera::rh::proj::directx::perspective(
            60.0_f32.to_radians(),
            16.0 / 9.0,
            0.05,
            100.0,
        ),
        DepthRange::ZeroToOne,
    );
    field.prime(eye, &view);
    for _ in 0_u32..80 {
        field.schedule(eye, &view);
    }
    // Establish the full set of dirty cells in isolation, including the
    // level and the sector mask. Then vacate exactly that region again.
    let behind = Aabb {
        min: [-0.9, 0.0, 21.5],
        max: [0.9, 2.0, 22.8],
    };
    field.changed(Some(behind), Change::Geometry);
    field.schedule(eye, &view);
    let mut pending = field
        .jobs
        .iter()
        .copied()
        .filter(|job| job[3] & 4_i32 != 0_i32)
        .collect::<BTreeSet<_>>();
    assert!(pending.iter().any(|job| job[3] >> 3_u32 == 0x00ff_ffff_i32));
    assert!(pending.iter().any(|job| job[3] & 1_i32 == 0_i32));
    assert!(pending.iter().any(|job| job[3] & 1_i32 != 0_i32));
    field.changed(Some(behind), Change::Geometry);
    // A large swept region remains in view on every frame. Even its
    // interior alone spans far more than three bursts of complete cells.
    let foreground = Aabb {
        min: [-18.0, 0.0, -29.0],
        max: [18.0, 3.0, -7.0],
    };
    for _ in 0_u32..60 {
        field.changed(Some(foreground), Change::Geometry);
        field.schedule(eye, &view);
        for job in &field.jobs {
            let _ = pending.remove(job);
        }
        if pending.is_empty() {
            return Ok(());
        }
    }
    Err(format!("{} vacated cells still pending", pending.len()))
}

#[test]
fn stationary_coverage_scroll_and_invalidation_are_bounded() -> Result<(), String> {
    let mut field = room_field(QualityLevel::Low)?;
    let view = Frustum::from_view_projection(&Mat4::IDENTITY, DepthRange::NegativeOneToOne);
    let eye = Vec3::Y;
    let mut serviced = BTreeSet::new();
    for _iteration in 0_u32..360 {
        field.schedule(eye, &view);
        assert!(field.jobs.len() <= MAX_UPDATES, "excessive jobs");
        for &[x, y, z, flags] in &field.jobs {
            let first = serviced.insert((x, y, z, flags & 1_i32));
            assert_eq!(
                first,
                flags & 2_i32 != 0_i32,
                "preserve history between stationary updates"
            );
        }
    }
    assert_eq!(serviced.len(), field.active, "background starvation");
    let previous = field.lower;
    let shifted = Vec3::new(1.9, 1.0, 0.0);
    for _frame in 0_u32..60 {
        field.schedule(shifted, &view);
        for &[x, y, z, flags] in &field.jobs {
            let incoming = serviced.insert((x, y, z, flags & 1_i32));
            assert_eq!(
                incoming,
                flags & 2_i32 != 0_i32,
                "only newly occupied cells reset"
            );
        }
    }
    assert_ne!(previous, field.lower, "near lattice scrolled");
    let area = Some(Aabb::from_point(shifted.to_array()));
    field.changed(area, Change::Radiance);
    field.schedule(shifted, &view);
    assert!(field.jobs.iter().any(|job| job[3] & 4_i32 != 0_i32));
    assert!(
        field.jobs.iter().all(|job| job[3] >> 3_u32 == 0_i32),
        "moving a light keeps the visibility map"
    );
    field.changed(area, Change::Geometry);
    // At the near cell (0,0,0) the first change is mostly +X, the
    // second mostly -Z. Neither can invalidate the other side of the room.
    field.changed(Some(Aabb::from_point([0.7, 0.5, 0.0])), Change::Geometry);
    field.changed(area, Change::Power);
    field.schedule(shifted, &view);
    let complete = |job: &&[i32; 4]| {
        if job[3] >> 3_u32 == 0_i32 {
            job[3] & 2_i32 != 0_i32
        } else {
            job[3] & 4_i32 != 0_i32
        }
    };
    let expanded = field.jobs.iter().take_while(complete).count();
    assert!(expanded > 0);
    let switched = field
        .jobs
        .iter()
        .take_while(|job| job[3] & 2_i32 != 0_i32)
        .count();
    assert_eq!(
        usize::try_from(field.switch_groups()[0]).ok(),
        Some(switched)
    );
    assert_eq!(expanded, field.jobs.iter().filter(complete).count());
    assert_eq!(
        usize::try_from(field.trace_groups()).ok(),
        Some(field.jobs.len().saturating_add(expanded.saturating_mul(7)))
    );
    let origin = field
        .jobs
        .iter()
        .find(|&&[x, y, z, flags]| [x, y, z] == [0_i32; 3] && flags & 1_i32 == 0_i32);
    let changed_sectors = (1_i32 << 3_u32) | (1_i32 << 16_u32);
    assert_eq!(
        origin.map(|job| job[3]),
        Some((changed_sectors << 3_u32) | 0b110_i32),
        "retain both caster regions and the switch without resetting unrelated directions"
    );
    field.changed(None, Change::Power);
    field.schedule(shifted, &view);
    assert!(
        !field.jobs.is_empty()
            && field
                .jobs
                .iter()
                .all(|[_, _, _, flags]| flags & 2_i32 != 0_i32),
        "reset switched lighting"
    );
    Ok(())
}
