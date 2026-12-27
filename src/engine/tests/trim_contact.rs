//! CPU checks for contact clipping, ordered trim ownership and exposed patches.
use super::{Contacts, area};
use crate::engine::{
    level::{LevelDef, LevelSurfaces},
    render::Vertex,
};
use glam::Vec3;

fn polygon(points: [[f32; 3]; 4]) -> Vec<Vertex> {
    points
        .into_iter()
        .map(|pos| Vertex {
            pos,
            ..Vertex::UNLIT
        })
        .collect()
}

#[test]
fn circular_junction_cuts_buried_faces_and_trim_caps_have_one_owner() -> Result<(), String> {
    let level: LevelDef = serde_json::from_value(serde_json::json!({
      "schema":"places-level","format_version":1_u32,"id":"contact","name":"Contact",
      "spawn":{"x":1.0_f32,"z":1.0_f32},"rooms":[{"width":6.0_f32,"depth":6.0_f32,"height":3.0_f32}],
      "walls":[{"x":0.0_f32,"z":1.9_f32,"width":4.0_f32,"depth":0.2_f32,"height":3.0_f32,"trim":{"placement":"none"}}],
      "pillars":[{"x":3.0_f32,"z":2.0_f32,"radius":0.5_f32,"height":3.0_f32,"segments":32_u32}],
      "baseboards":[
        {"x":0.0_f32,"z":4.0_f32,"length":2.0_f32,"thickness":0.1_f32,"height":0.1_f32},
        {"x":1.9_f32,"z":4.0_f32,"length":2.0_f32,"thickness":0.1_f32,"height":0.1_f32,"rotation_degrees":270.0_f32},
        {"x":0.0_f32,"z":4.0_f32,"length":2.0_f32,"thickness":0.1_f32,"height":0.1_f32}
      ]
    })).map_err(|error|error.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let surfaces = LevelSurfaces::new(&level);
    let contacts = Contacts::new(&level, &surfaces, &[]);
    let pieces = contacts.clip(
        polygon([
            [0.0_f32, 0.0_f32, 2.1_f32],
            [4.0_f32, 0.0_f32, 2.1_f32],
            [4.0_f32, 3.0_f32, 2.1_f32],
            [0.0_f32, 3.0_f32, 2.1_f32],
        ]),
        Vec3::Z,
        None,
        super::PatchKind::Wall,
    );
    let visible_area: f32 = pieces.iter().map(|piece| area(piece)).sum();
    assert!(
        (9.0..9.2).contains(&visible_area),
        "wall must stop on the rendered circular polygon, retaining both exposed sides"
    );
    assert!(
        pieces.iter().flatten().all(|vertex| {
            let x = vertex.pos[0];
            x <= 2.52_f32 || x >= 3.48_f32
        }),
        "a wall face buried in the pillar cannot leave a protruding interior cap"
    );
    let first = contacts.clip(
        polygon([
            [0.0_f32, 0.1_f32, 4.0_f32],
            [2.0_f32, 0.1_f32, 4.0_f32],
            [2.0_f32, 0.1_f32, 4.1_f32],
            [0.0_f32, 0.1_f32, 4.1_f32],
        ]),
        Vec3::Y,
        Some(0),
        super::PatchKind::Wall,
    );
    let second = contacts.clip(
        polygon([
            [1.9_f32, 0.1_f32, 4.0_f32],
            [1.8_f32, 0.1_f32, 4.0_f32],
            [1.8_f32, 0.1_f32, 6.0_f32],
            [1.9_f32, 0.1_f32, 6.0_f32],
        ]),
        Vec3::Y,
        Some(1),
        super::PatchKind::Wall,
    );
    let union_area: f32 = first
        .iter()
        .chain(second.iter())
        .map(|piece| area(piece))
        .sum();
    assert!(
        (union_area - 0.39_f32).abs() < 0.00001_f32,
        "an overlapping trim cap is owned exactly once, without z-fighting or a hole; area={union_area}"
    );
    assert!(
        roundoff_fragment_is_removed(&contacts),
        "sub-micrometre intersection residue cannot reach mesh/chart publication"
    );
    assert!(
        (duplicate_front_area(&contacts, 0) + duplicate_front_area(&contacts, 2) - 0.19_f32).abs()
            < 0.00001_f32,
        "manual and automatic coplanar trim fronts have one owner, like their caps"
    );
    bare_floor_excludes_hidden_receivers(&level);
    Ok(())
}

fn duplicate_front_area(contacts: &Contacts, owner: usize) -> f32 {
    contacts
        .clip(
            polygon([
                [0.0, 0.0, 4.1],
                [2.0, 0.0, 4.1],
                [2.0, 0.1, 4.1],
                [0.0, 0.1, 4.1],
            ]),
            Vec3::Z,
            Some(owner),
            super::PatchKind::Wall,
        )
        .iter()
        .map(|piece| area(piece))
        .sum()
}

fn bare_floor_excludes_hidden_receivers(level: &LevelDef) {
    let mut bare = level.clone();
    bare.pillars.clear();
    bare.baseboards.clear();
    for wall in &mut bare.walls {
        wall.trim = None;
    }
    let bare_contacts = Contacts::new(&bare, &LevelSurfaces::new(&bare), &[]);
    let floor = bare_contacts.clip(
        polygon([
            [0.0, 0.0, 3.0],
            [4.0, 0.0, 3.0],
            [4.0, 0.0, 1.9],
            [0.0, 0.0, 1.9],
        ]),
        Vec3::Y,
        None,
        super::PatchKind::Floor,
    );
    let exposed_area: f32 = floor.iter().map(|piece| area(piece)).sum();
    assert!(
        (exposed_area - 3.6).abs() < 0.00001,
        "floor charts must exclude the buried receiver strip at a bare wall contact"
    );
    assert!(
        floor
            .iter()
            .flatten()
            .all(|vertex| vertex.pos[2] >= 2.1 - 0.00001),
        "visible floor interpolation cannot include a receiver inside the wall"
    );
}

fn roundoff_fragment_is_removed(contacts: &Contacts) -> bool {
    // The second case retains the measured near-coincident contact corners
    // from native ceiling validation, translated onto this tiny fixture.
    [
        [
            [3.1, 0.0, 2.49],
            [3.1, 0.09, 2.49],
            [3.1, 0.09, 2.490_000_2],
            [3.1, 0.0, 2.490_000_2],
        ],
        [
            [3.361_115_5, 3.0, 2.490_458_3],
            [3.459_622_4, 3.0, 2.409_615_8],
            [3.459_615_7, 3.0, 2.409_623_4],
            [3.459_615_7, 3.0, 2.409_623_4],
        ],
    ]
    .into_iter()
    .all(|points| {
        let [corner_a, corner_b, corner_c, corner_d] = points.map(|pos| Vertex {
            pos,
            ..Vertex::UNLIT
        });
        let mut vertices = vec![corner_a, corner_b, corner_c, corner_a, corner_c, corner_d];
        super::clip_quad(contacts, &mut vertices, 0, super::PatchKind::Wall, None);
        vertices.is_empty()
    })
}

#[test]
fn arch_facets_do_not_subdivide_the_room_ceiling_beyond_the_wall() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"arched","name":"Arched",
        "spawn":{"x":1,"z":1},"rooms":[{"width":8,"depth":8,"height":3}],
        "walls":[{"x":1,"z":3,"width":6,"depth":0.25,"openings":[
            {"shape":"arch","offset":0.75,"width":1.6,"height":2.2},
            {"shape":"arch","offset":3.75,"width":1.6,"height":2.2}
        ]}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    for _ in 0_u8..2 {
        crate::engine::loader::validate_level(&level)?;
        let contacts = Contacts::new(&level, &LevelSurfaces::new(&level), &[]);
        let pieces = contacts.clip(
            polygon([
                [0.0, 3.0, 0.0],
                [8.0, 3.0, 0.0],
                [8.0, 3.0, 8.0],
                [0.0, 3.0, 8.0],
            ]),
            Vec3::NEG_Y,
            None,
            super::PatchKind::Ceiling,
        );
        let visible: f32 = pieces.iter().map(|piece| area(piece)).sum();
        assert!(
            (visible - 62.5).abs() < 0.0001,
            "only the 6 by 0.25 m footprint meets the ceiling, got {visible}"
        );
        assert!(
            pieces.len() <= 4,
            "one continuous lintel needs at most four outside strips, got {}",
            pieces.len()
        );
        let wall = level.walls.first_mut().ok_or("missing fixture wall")?;
        std::mem::swap(&mut wall.x, &mut wall.z);
        std::mem::swap(&mut wall.width, &mut wall.depth);
    }
    Ok(())
}

#[test]
fn rounded_chord_corners_preserve_coverage_and_winding() {
    // A chord cut twice. The middle corner rounds just inside the segment
    // between its neighbours. A fan from either endpoint folds over itself.
    let mut corners = [
        [11.8, 5.297_668_5],
        [10.686_119, 4.702_285_3],
        [10.5, 4.602_802_3],
        [10.5, 4.987_053_4],
        [11.8, 5.412_587],
    ]
    .map(|[x, z]| Vertex {
        pos: [x, 0.0, z],
        uv: [z, -x],
        ..Vertex::UNLIT
    });
    let edge = |a: &Vertex, b: &Vertex| {
        f64::from(a.pos[2]).mul_add(
            f64::from(b.pos[0]),
            -f64::from(a.pos[0]) * f64::from(b.pos[2]),
        )
    };
    for normal in [Vec3::Y, Vec3::NEG_Y] {
        let expected: f64 = corners
            .iter()
            .zip(corners.iter().cycle().skip(1))
            .map(|(a, b)| edge(a, b))
            .sum();
        for _ in 0..corners.len() {
            let mut piece = super::clean_polygon(corners.to_vec());
            let mut vertices = Vec::new();
            super::emit_clipped_piece(&mut vertices, &mut piece, normal);
            assert_eq!(vertices.len(), 18);
            assert!(corners.iter().all(|v| vertices.contains(v)));
            assert!(vertices.iter().all(|v| corners.contains(v)));
            let mut total = 0.0_f64;
            for [a, b, c, ..] in vertices.as_chunks::<6>().0 {
                let signed = edge(a, b) + edge(b, c) + edge(c, a);
                assert!(
                    signed * f64::from(normal.y) > 0.0_f64,
                    "reversed contact triangle, doubled area {signed}"
                );
                total += signed;
            }
            assert!((total - expected).abs() < 1.0e-12_f64);
            corners.rotate_left(1);
        }
        corners.reverse();
    }
}
