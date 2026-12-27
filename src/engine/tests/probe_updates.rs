//! Probe GPU ABI and temporal coverage contracts.

use super::{PUBLISH, SCROLL, TRACE, VIEW_BYTES, WORLD_GRID};
use crate::engine::level::LevelDef;
use crate::engine::lighting::indirect::{Change, Field, MAX_UPDATES};
use crate::engine::quality::QualityLevel;
use crate::engine::spatial::{Aabb, DepthRange, Frustum};
use glam::{Mat4, Vec3};
use std::collections::BTreeSet;

#[test]
fn probe_kernels_and_update_uniform_match_the_host() -> Result<(), String> {
    use wgpu::naga::{
        TypeInner,
        valid::{Capabilities, ValidationFlags, Validator},
    };
    for source in [TRACE, PUBLISH, WORLD_GRID, SCROLL] {
        let module =
            wgpu::naga::front::wgsl::parse_str(source).map_err(|e| e.emit_to_string(source))?;
        let _info = Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .map_err(|e| e.emit_to_string(source))?;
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

fn room_field() -> Result<Field, String> {
    let room = LevelDef::from_json(
        r#"{
         "schema":"places-level","format_version":1,"id":"probes","name":"Probes",
         "spawn":{"x":0,"z":0},"rooms":[{"x":-30,"z":-30,"width":60,"depth":60,"height":3}]
        }"#,
    )
    .map_err(|error| error.to_string())?;
    Ok(Field::new(QualityLevel::Low, &room))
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
    assert_eq!(
        field.fixed_edges(),
        3_i32,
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
    assert_eq!(field.fixed_edges() & 2_i32, 0_i32, "moving upper edge");
    assert!(
        field.jobs.is_empty(),
        "free camera is well outside the playable volume"
    );
    Ok(())
}

#[test]
fn camera_jump_restarts_nearby_coverage_in_both_directions() -> Result<(), String> {
    let mut field = room_field()?;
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
    let mut field = room_field()?;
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
fn stationary_coverage_scroll_and_invalidation_are_bounded() -> Result<(), String> {
    let mut field = room_field()?;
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
