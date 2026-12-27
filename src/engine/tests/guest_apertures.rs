//! A passage is authored in world space. Only the hinged leaf uses local floor height.
use super::aperture;
use crate::engine::{
    door::Doors,
    entities::guest_acoustics::{Layout, crosses},
    level::{LevelDef, OpeningShape},
};
use glam::Vec3;

fn entry_level() -> Result<LevelDef, String> {
    LevelDef::from_json(
        r#"{
      "schema":"places-level","format_version":1,"id":"guest_portal","name":"Guest portal",
      "spawn":{"x":1,"z":1},
      "rooms":[{"x":0,"z":0,"width":8,"depth":10,"height":4,"floor_y":2}],
      "walls":[{"x":0,"z":5,"y":2,"width":8,"depth":0.2,"height":4,
        "openings":[{"offset":3,"width":2,"height":2}]}],
      "doors":[{"id":"door","x":3,"z":5.1,"width":2,"height":2,"open_speed_degrees":180}],
      "props":[{"id":"guest","model":"tall-guest","x":4,"z":3,"solid":false,
        "tall_guest":{"passages":[{"id":"cross","entry":[4,2,4.1],"exit":[4,2,6.1]}]}}]
    }"#,
    )
    .map_err(|error| error.to_string())
}

#[test]
fn absolute_lintel_and_sensing_height_follow_the_wall_on_either_axis() -> Result<(), String> {
    for (floor, sill, height, sound) in [
        (2.0, 0.0, 2.0, 3.0),
        (0.0, 0.5, 1.0, 1.0),
        (-3.0, 0.2, 3.0, -1.6),
    ] {
        let mut level = entry_level()?;
        level.rooms.first_mut().ok_or("room")?.floor_y = floor;
        let mut from = Vec3::new(4.0, floor, 4.1);
        let mut to = Vec3::new(4.0, floor, 6.1);
        for along_x in [true, false] {
            let wall = level.walls.first_mut().ok_or("wall")?;
            wall.y = floor;
            let opening = wall.openings.first_mut().ok_or("cut")?;
            opening.sill = sill;
            opening.height = height;
            if !along_x {
                std::mem::swap(&mut wall.x, &mut wall.z);
                std::mem::swap(&mut wall.width, &mut wall.depth);
                from = Vec3::new(4.1, floor, 4.0);
                to = Vec3::new(6.1, floor, 4.0);
            }
            let forward = aperture(&level, from, to).ok_or("directed passage")?;
            let back = aperture(&level, to, from).ok_or("reverse passage")?;
            assert!(
                (forward.center.y - floor - sill).abs() < 1e-5
                    && (forward.top - floor - sill - height).abs() < 1e-5,
                "expected absolute sill and lintel over floor {floor}, got {}..{}",
                forward.center.y,
                forward.top
            );
            assert!(
                forward.near == back.far
                    && forward.far == back.near
                    && from.distance(forward.near) < from.distance(forward.far),
                "entry side follows travel"
            );
            let layout = Layout::build(&level);
            let portal = layout.portals.first().ok_or("sound portal")?;
            assert!(
                portal
                    .center
                    .abs_diff_eq(from.midpoint(to).with_y(sound), 1e-5),
                "sensing point respects the cap: {:?}",
                portal.center
            );
        }
    }
    Ok(())
}

#[test]
fn elevated_sound_segment_crosses_only_the_closed_leaf() -> Result<(), String> {
    let level = entry_level()?;
    let layout = Layout::build(&level);
    let portal = layout.portals.first().ok_or("sound portal")?;
    let (near, far) = portal.sides(Vec3::new(4.0, 3.6, 3.0));
    assert!(
        layout.geometry.static_clear(near, far),
        "portal must pass below the lintel at {:?}",
        portal.center
    );
    let mut doors = Doors::from_level(&level);
    assert!(
        crosses(near, far, &doors.get(0).ok_or("closed")?.collider()),
        "closed leaf interrupts the sound path"
    );
    let _opened = doors.request_open("door");
    let _moved = doors.advance(1.0, |_, _| false);
    assert!(
        !crosses(near, far, &doors.get(0).ok_or("open")?.collider()),
        "the open leaf no longer interrupts the segment"
    );
    Ok(())
}

#[test]
fn clipped_holes_and_offset_arch_obey_the_local_clearance() -> Result<(), String> {
    let mut level = entry_level()?;
    let from = Vec3::new(4.0, 2.0, 4.1);
    let to = Vec3::new(4.0, 2.0, 6.1);
    let host = level.walls.first_mut().ok_or("wall")?;
    host.height = Some(2.4);
    host.openings.first_mut().ok_or("cut")?.sill = 2.2;
    let hole = aperture(&level, from, to).ok_or("partial cut")?;
    assert!(
        (hole.top - 4.4).abs() < 1e-5
            && Layout::build(&level)
                .portals
                .first()
                .is_some_and(|p| (p.center.y - 4.3).abs() < 1e-5),
        "a partial cut only offers the surviving height"
    );
    level.walls.first_mut().ok_or("wall")?.height = Some(2.0);
    assert!(
        aperture(&level, from, to).is_none() && Layout::build(&level).portals.is_empty(),
        "no opening remains"
    );
    let cut = level
        .walls
        .first_mut()
        .and_then(|wall| wall.openings.first_mut())
        .ok_or("cut")?;
    cut.sill = 0.0;
    cut.recess = Some(serde_json::from_str(r#"{"depth":0.1}"#).map_err(|error| error.to_string())?);
    assert!(
        aperture(&level, from, to).is_none() && Layout::build(&level).portals.is_empty(),
        "a recess has a back"
    );
    let arch = level
        .walls
        .first_mut()
        .and_then(|section| section.openings.first_mut())
        .ok_or("cut")?;
    arch.recess = None;
    arch.shape = OpeningShape::Arch;
    let offset = aperture(&level, from.with_x(3.1), to.with_x(3.1)).ok_or("edge")?;
    assert!(
        offset.top < 3.6 && offset.top > 3.0,
        "arch spring, not the crown, bounds off-centre entry: {}",
        offset.top
    );
    Ok(())
}

#[test]
fn coincident_passages_choose_the_entry_storey_in_both_orders() -> Result<(), String> {
    let mut level = entry_level()?;
    let mut other = level.walls.first().ok_or("wall")?.clone();
    other.y = 8.0;
    level.walls.push(other);
    let mut upper = level.rooms.first().ok_or("room")?.clone();
    upper.floor_y = 8.0;
    level.rooms.push(upper);
    for shifted in [false, true] {
        if shifted {
            level.walls.last_mut().ok_or("upper")?.z = 4.8;
        }
        for _ in 0_u8..2 {
            for y in [2.0, 8.0] {
                let a = Vec3::new(4.0, y, 4.1);
                let b = Vec3::new(4.0, y, 6.1);
                for (from, to) in [(a, b), (b, a)] {
                    let hole = aperture(&level, from, to).ok_or("cut")?;
                    assert!(
                        (hole.center.y - y).abs() < 1e-5,
                        "passage at {y} picked {}, shifted {shifted}",
                        hole.center.y
                    );
                }
            }
            level.walls.reverse();
            level.rooms.reverse();
        }
    }
    Ok(())
}

// Exercise both derived directions, then interrupt the first live sample.
// One skin and two short sweep windows suffice to check the retry contract.
#[test]
fn a_staged_bow_still_requires_a_clear_live_sweep() -> Result<(), String> {
    use crate::engine::{
        collision::WallAabb, collision_index::CollisionIndex, entities::WorldContext,
        level::WalkableFloor, tall_guest,
    };
    let level = entry_level()?;
    let mut guest = tall_guest::load(&level)?.pop().ok_or("guest")?;
    let goal = Vec3::new(4.0, 2.0, 8.0);
    let [forward, reverse] = guest.stages.as_slice() else {
        return Err("missing directed stages".into());
    };
    let start = guest.state.position;
    let bow = forward.approach(start, goal).ok_or("forward bow")?;
    assert!(
        bow.z < 4.9
            && reverse.approach(start, goal).is_none()
            && reverse
                .approach(goal, start)
                .is_some_and(|back| back.z > 5.3),
        "only stage on the entry side: {bow:?}"
    );
    let feet = Vec3::new(1.0, 2.0, 1.0);
    let walls = level.collision_aabbs();
    let ctx = WorldContext {
        delta_seconds: 1.0 / 120.0,
        player_walk_speed: 3.75,
        feet_from: feet,
        feet,
        eye: Vec3::new(1.0, 3.6, 1.0),
        body_height: 1.8,
        body_half: 0.4,
        form_model: None,
        walls: &walls,
        index: &CollisionIndex::build(&walls),
        floor: &WalkableFloor::from_level(&level),
        nav: None,
    };
    guest.state.position = bow;
    guest.state.blend_time = super::BLEND;
    let closed = Doors::from_level(&level).colliders();
    let obstacle = WallAabb::with_y(3.0, 2.0, 2.0, 2.0, 4.0, 3.0);
    assert!(
        guest.maybe_passage(goal, ctx.delta_seconds) && guest.passage_plan.is_some(),
        "stage must schedule a sweep"
    );
    guest.check_passage_plan(&ctx, &closed, &[obstacle]);
    assert!(
        guest.state.transit.is_none()
            && guest.state.position == bow
            && guest.passage_plan.is_none()
            && guest.next_passage_check > guest.state.clock,
        "reject a swept collision without advancing the pose"
    );
    assert!(
        guest.maybe_passage(goal, ctx.delta_seconds) && guest.passage_plan.is_none(),
        "retain the retry delay"
    );
    guest.state.clock = guest.next_passage_check;
    assert!(
        guest.maybe_passage(goal, ctx.delta_seconds),
        "retry after the obstruction moves"
    );
    guest.check_passage_plan(&ctx, &[], &[]);
    assert!(
        guest
            .passage_plan
            .as_ref()
            .is_some_and(|plan| plan.next_sample > 0.0)
            && guest.state.position == bow,
        "the fresh sweep may advance its candidate only"
    );
    Ok(())
}

#[test]
fn a_lintel_at_foot_height_does_not_steal_the_upper_entry() -> Result<(), String> {
    let mut level = entry_level()?;
    let mut upper = level.walls.first().ok_or("wall")?.clone();
    let lower = level.walls.first_mut().ok_or("wall")?;
    lower.z = 4.8;
    lower.y = 0.0;
    lower.openings.first_mut().ok_or("opening")?.height = 4.0;
    upper.y = 4.0;
    level.walls.push(upper);
    for _ in 0_u8..2 {
        for y in [0.0_f32, 4.0] {
            let a = Vec3::new(4.0, y, 4.0);
            let b = Vec3::new(4.0, y, 6.0);
            for (from, to) in [(a, b), (b, a)] {
                let crossing = aperture(&level, from, to).ok_or("aperture")?;
                assert!(
                    (crossing.center.y - y).abs() < 1.0e-5,
                    "{from:?}: {}..{}",
                    crossing.center.y,
                    crossing.top
                );
            }
        }
        level.walls.reverse();
    }
    Ok(())
}
