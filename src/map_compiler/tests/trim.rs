//! Essential bounded CPU regression: regeneration/joins, opening bands and
//! contact subtraction are not covered by the former primitive paths. These
//! tiny scenes perform no bake, texture decode, GPU work or external I/O.
use crate::engine::{
    assets::AssetCatalog,
    level::{LevelDef, LevelSurfaces},
    loader::validate_level,
};
use crate::map_compiler::prepare_level;
use serde_json::json;

fn catalog() -> Result<AssetCatalog, String> {
    AssetCatalog::from_json_str(
        r#"{"format_version":2,"assets":[
      {"id":"wall","display_name":"Wall","asset_class":"core","asset_type":"material","source":"definition","texture":"tex","baseboard":"trim"},
      {"id":"trim","display_name":"Trim","asset_class":"core","asset_type":"material","source":"definition","texture":"tex"},
      {"id":"tex","display_name":"PNG","asset_class":"core","asset_type":"texture","source":"file","model":"unused.png"}
    ]}"#,
    )
}
fn scene() -> serde_json::Value {
    json!({"schema":"places-level","format_version":1_u32,"id":"trim","name":"Trim fit",
        "spawn":{"x":1.0_f32,"z":1.0_f32},"defaults":{"wall":"wall"},
        "rooms":[{"width":8.0_f32,"depth":8.0_f32,"height":3.0_f32}]})
}
fn parse(raw: serde_json::Value) -> Result<LevelDef, String> {
    let level = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    validate_level(&level)?;
    Ok(level)
}
fn front_point(board: &crate::engine::level::BaseboardDef, end: bool) -> (f32, f32) {
    let (low, high) = board.span_at(board.thickness());
    let along = if end { high } else { low };
    let (dx, dz) = board.direction();
    let (ax, az) = board.across();
    (
        dx.mul_add(along, ax.mul_add(board.thickness(), board.x)),
        dz.mul_add(along, az.mul_add(board.thickness(), board.z)),
    )
}

fn assert_front_texture_phase(pair: &[crate::engine::level::BaseboardDef]) -> Result<(), String> {
    let [current, next] = pair else {
        return Err("Expected adjacent trim faces".into());
    };
    let (_, end) = current.span_at(current.thickness());
    let (start, _) = next.span_at(next.thickness());
    assert!(
        (current.uv_offset + end - next.uv_offset - start).abs() < 0.00001_f32,
        "mitered fronts share a continuous physical texture phase"
    );
    Ok(())
}

#[test]
fn attached_rings_close_at_every_corner_and_regenerate_without_stacking() -> Result<(), String> {
    let catalog = catalog()?;
    for (placement, bands) in [("none", 0_usize), ("bottom", 1), ("top", 1), ("both", 2)] {
        let mut raw = scene();
        drop(raw.as_object_mut().ok_or("Expected source object")?.insert("columns".into(), json!([{"x":2.0_f32,"z":2.0_f32,"width":0.6_f32,"depth":1.1_f32,"trim":{"placement":placement,"material":"trim"}}])));
        drop(raw.as_object_mut().ok_or("Expected source object")?.insert("pillars".into(), json!([{"x":5.0_f32,"z":4.0_f32,"radius":0.45_f32,"segments":16_u32,"trim":{"placement":placement,"height":0.12_f32,"thickness":0.03_f32,"material":"trim"}}])));
        let mut level = parse(raw)?;
        prepare_level(&mut level, &catalog, None);
        assert_eq!(
            level.baseboards.len(),
            20_usize.saturating_mul(bands),
            "each perimeter has exactly one requested band"
        );
        for ring in level
            .baseboards
            .get(..4_usize.saturating_mul(bands))
            .unwrap_or_default()
            .as_chunks::<4>()
            .0
            .iter()
            .map(<[crate::engine::level::BaseboardDef; 4]>::as_slice)
            .chain(
                level
                    .baseboards
                    .get(4_usize.saturating_mul(bands)..)
                    .unwrap_or_default()
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .map(<[crate::engine::level::BaseboardDef; 16]>::as_slice),
            )
        {
            for pair in ring.windows(2) {
                assert_front_texture_phase(pair)?;
            }
            for (current, next) in ring
                .iter()
                .zip(ring.iter().cycle().skip(1))
                .take(ring.len())
            {
                let a = front_point(current, true);
                let b = front_point(next, false);
                assert!(
                    (a.0 - b.0).hypot(a.1 - b.1) < 0.00001_f32,
                    "mitered outer edges meet without gaps or overlap"
                );
                assert_eq!(
                    current.material.as_deref(),
                    Some("trim"),
                    "material selection survives generation"
                );
            }
        }
        let once = serde_json::to_value(&level).map_err(|e| e.to_string())?;
        prepare_level(&mut level, &catalog, None);
        assert_eq!(
            serde_json::to_value(&level).map_err(|e| e.to_string())?,
            once,
            "repeat preparation replaces output without changing it"
        );
        if let Some(pillar) = level.pillars.first_mut() {
            pillar.x += 0.5_f32;
            pillar.radius = 0.7_f32;
        }
        prepare_level(&mut level, &catalog, None);
        assert_eq!(
            level.baseboards.len(),
            20_usize.saturating_mul(bands),
            "move and radius edits regenerate rather than stack"
        );
        assert!(
            level
                .collision_aabbs()
                .iter()
                .any(|solid| solid.min_x > 4.0_f32 && solid.max_x < 7.0_f32),
            "round pillar uses existing round collision decomposition"
        );
    }
    Ok(())
}

#[test]
fn wall_trim_splits_only_intersecting_openings_and_refuses_gapped_contacts() -> Result<(), String> {
    let catalog = catalog()?;
    let mut raw = scene();
    drop(raw.as_object_mut().ok_or("Expected source object")?.insert(
        "walls".into(),
        json!([{"x":0.0_f32,"z":0.0_f32,"width":8.0_f32,"depth":0.2_f32,"height":3.0_f32,
        "openings":[{"offset":2.0_f32,"width":1.0_f32,"height":2.1_f32}],
        "trim":{"placement":"both","material":"trim"}}]),
    ));
    let mut level = parse(raw.clone())?;
    crate::map_compiler::trim::validate_attachments(&level)?;
    prepare_level(&mut level, &catalog, None);
    assert_eq!(
        level.baseboards.len(),
        3,
        "doorway splits bottom band and leaves ceiling band continuous"
    );
    assert_eq!(
        level
            .baseboards
            .iter()
            .filter(|b| b.base_y(&LevelSurfaces::new(&level)) < 0.1_f32)
            .count(),
        2,
        "only floor-reaching opening cuts the bottom band"
    );
    *raw.pointer_mut("/walls/0/trim/placement")
        .ok_or("Missing wall attachment")? = json!("none");
    let mut disabled = parse(raw.clone())?;
    prepare_level(&mut disabled, &catalog, None);
    assert!(
        disabled.baseboards.is_empty(),
        "explicit None disables the catalog's automatic trim too"
    );
    *raw.pointer_mut("/walls/0/trim/placement")
        .ok_or("Missing wall attachment")? = json!("both");
    drop(
        raw.pointer_mut("/walls/0")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or("Missing wall")?
            .insert("y".into(), json!(0.02_f32)),
    );
    assert!(
        parse(raw).is_err(),
        "a visible floor gap must be refused before applying or compiling"
    );
    Ok(())
}

#[test]
fn attached_and_automatic_boards_use_the_wall_storey() -> Result<(), String> {
    let catalog = catalog()?;
    let mut level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"trim","name":"Trim","spawn":{"x":1,"z":1},
        "defaults":{"wall":"wall"},
        "rooms":[{"width":8,"depth":8,"height":3},{"width":8,"depth":8,"floor_y":4,"height":3.5}],
        "walls":[{"x":1,"z":2,"y":4,"width":5,"depth":0.2,"trim":{"placement":"both","material":"trim"}},
                 {"x":1,"z":5,"y":4,"width":5,"depth":0.2}]
    }"#).map_err(|e|e.to_string())?;
    for _ in 0_u8..2 {
        validate_level(&level)?;
        prepare_level(&mut level, &catalog, None);
        assert_eq!(level.baseboards.len(), 6);
        let floor_count = level.baseboards.iter().filter(|b| b.y == Some(4.0)).count();
        assert_eq!(floor_count, 4);
        assert_eq!(
            level
                .baseboards
                .iter()
                .filter(|b| b.y.is_some_and(|y| (y + b.height - 7.5).abs() < 1.0e-5))
                .count(),
            2
        );
        level.rooms.reverse();
    }
    Ok(())
}

#[test]
fn arc_trim_follows_both_chords_and_keeps_the_front_phase() -> Result<(), String> {
    let catalog = catalog()?;
    for sweep in [180.0_f32, -180.0, 360.0, -360.0] {
        let mut raw = scene();
        drop(raw.as_object_mut().ok_or("scene")?.insert("arc_walls".into(),json!([{
            "x":4.0_f32,"z":4.0_f32,"radius":2.0_f32,"thickness":0.2_f32,
            "start_degrees":-30.0_f32,"sweep_degrees":sweep,"segments":6_u32,
            "trim":{"placement":"bottom","height":0.12_f32,"thickness":0.03_f32,"material":"trim"}
        }])));
        let mut level = parse(raw)?;
        prepare_level(&mut level, &catalog, None);
        assert_eq!(level.baseboards.len(), 12);
        for (ring, radius) in level
            .baseboards
            .as_chunks::<6>()
            .0
            .iter()
            .zip([2.1_f32, 1.9])
        {
            for run in ring {
                let chord = 2.0 * radius * (sweep.to_radians().abs() / 12.0).sin();
                assert!(
                    (run.length - chord).abs() < 1.0e-5,
                    "trim follows the straight chord"
                );
                assert!(
                    ((run.x - 4.0).hypot(run.z - 4.0) - radius).abs() < 1.0e-5,
                    "correct inner or outer radius"
                );
            }
            for pair in ring.windows(2) {
                assert_front_texture_phase(pair)?;
            }
            let first = front_point(ring.first().ok_or("first")?, false);
            let last = front_point(ring.last().ok_or("last")?, true);
            assert_eq!(
                (first.0 - last.0).hypot(first.1 - last.1) < 1.0e-5,
                sweep.abs() >= 360.0
            );
        }
    }
    Ok(())
}

#[test]
fn arc_uses_the_roof_over_the_drawn_wall_for_both_trim_bands() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"trim","name":"Trim",
        "spawn":{"x":1,"z":1},"defaults":{"wall":"wall"},
        "rooms":[{"x":-10,"z":-5,"width":20,"depth":10,"height":3},
                 {"x":-10,"z":-10,"width":20,"depth":5,"height":4}],
        "arc_walls":[{"x":0,"z":0,"radius":8,"thickness":0.2,
             "start_degrees":-30,"sweep_degrees":60,"segments":3,
             "trim":{"placement":"both","height":0.12,"thickness":0.03,"material":"trim"}}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    validate_level(&level)?;
    prepare_level(&mut level, &catalog()?, None);
    assert_eq!(level.baseboards.len(), 12);
    for base in [0.0_f32, 3.88] {
        assert_eq!(
            level
                .baseboards
                .iter()
                .filter(|b| b.y.is_some_and(|y| (y - base).abs() < 1.0e-5))
                .count(),
            6,
            "band at {base}"
        );
    }
    Ok(())
}

#[test]
fn only_bottom_trim_follows_the_floor_beside_a_varying_chord_roof() -> Result<(), String> {
    use crate::engine::level::TrimPlacement;
    let mut level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"trim","name":"Trim","spawn":{"x":1,"z":1},
        "rooms":[{"x":-10,"z":-10,"width":20,"depth":5.97,"height":3},
                 {"x":-10,"z":-4.03,"width":20,"depth":0.06,"height":4},
                 {"x":-10,"z":-3.97,"width":20,"depth":13.97,"height":3}],
        "arc_walls":[{"x":0,"z":0,"radius":4,"thickness":0.4,"start_degrees":0,"sweep_degrees":90,"segments":3,
            "trim":{"placement":"bottom","height":0.12,"thickness":0.03,"material":"trim"}}]
    }"#).map_err(|e|e.to_string())?;
    validate_level(&level)?;
    prepare_level(&mut level, &catalog()?, None);
    assert_eq!(level.baseboards.len(), 6);
    assert!(level.baseboards.iter().all(|b| b.y == Some(0.0)));
    level
        .arc_walls
        .first_mut()
        .and_then(|arc| arc.trim.as_mut())
        .ok_or("trim")?
        .placement = TrimPlacement::Both;
    assert!(validate_level(&level).is_err_and(|e| e.contains("varying roof")));
    Ok(())
}

#[test]
fn a_neighbouring_taller_ceiling_cannot_lift_trim_off_its_carrier() -> Result<(), String> {
    let mut level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"trim","name":"Trim",
        "spawn":{"x":1,"z":1},"defaults":{"wall":"wall"},
        "rooms":[{"width":4,"depth":4,"height":3},{"z":4,"width":4,"depth":4,"height":5}],
        "walls":[{"x":1,"z":3.8,"width":2,"depth":0.25,"trim":{"placement":"both","height":0.125,"material":"trim"}}]
    }"#).map_err(|e|e.to_string())?;
    validate_level(&level)?;
    prepare_level(&mut level, &catalog()?, None);
    assert_eq!(level.baseboards.len(), 4);
    let tops: Vec<_> = level
        .baseboards
        .iter()
        .filter_map(|b| b.y.filter(|y| *y > 0.01).map(|y| y + b.height))
        .collect();
    assert_eq!(
        tops,
        vec![3.0, 3.0],
        "each face stops at the wall's own flat top"
    );
    Ok(())
}

#[test]
fn a_low_roof_between_two_tall_faces_cannot_sink_an_attached_band_into_the_floor()
-> Result<(), String> {
    let mut level = LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"trim","name":"Trim",
        "spawn":{"x":1,"z":1},"defaults":{"wall":"wall"},
        "rooms":[{"width":4,"depth":3.9,"height":3},{"z":3.9,"width":4,"depth":0.2,"height":0.1},
                 {"z":4.1,"width":4,"depth":3.9,"height":3}],
        "walls":[{"x":1,"z":3.8,"width":2,"depth":0.4,"trim":{"placement":"both","height":0.125,"material":"trim"}}]
    }"#).map_err(|e|e.to_string())?;
    for height in [0.1_f32, 0.2, 0.25] {
        level.rooms.get_mut(1).ok_or("low roof")?.height = height;
        assert!(validate_level(&level).is_err_and(|e| e.contains("trim bands overlap or exceed")));
    }
    level.rooms.get_mut(1).ok_or("low roof")?.height = 0.5;
    validate_level(&level)?;
    prepare_level(&mut level, &catalog()?, None);
    assert_eq!(level.baseboards.len(), 4);
    for base in [0.0, 0.375] {
        assert_eq!(
            level
                .baseboards
                .iter()
                .filter(|board| board.y == Some(base))
                .count(),
            2
        );
    }
    Ok(())
}

#[test]
fn a_low_chord_cannot_carry_ceiling_trim_between_taller_flanks() -> Result<(), String> {
    let mut level = LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"trim","name":"Trim","spawn":{"x":1,"z":1},
        "rooms":[{"x":-10,"z":-10,"width":20,"depth":5.97,"height":3},
                 {"x":-10,"z":-4.03,"width":20,"depth":0.12,"height":2},
                 {"x":-10,"z":-3.91,"width":20,"depth":13.91,"height":3}],
        "arc_walls":[{"x":0,"z":0,"radius":4,"thickness":0.4,"start_degrees":0,"sweep_degrees":10,"segments":3,
            "trim":{"placement":"both","height":0.12,"thickness":0.03,"material":"trim"}}]
    }"#).map_err(|e|e.to_string())?;
    assert!(validate_level(&level).is_err_and(|e| e.contains("one flat ceiling")));
    level.rooms.get_mut(1).ok_or("roof")?.height = 3.0;
    validate_level(&level)?;
    prepare_level(&mut level, &catalog()?, None);
    assert_eq!(level.baseboards.len(), 12);
    assert_eq!(
        level
            .baseboards
            .iter()
            .filter(|b| b.y.is_some_and(|y| (y - 2.88).abs() < 1.0e-5))
            .count(),
        6
    );
    validate_level(&level)
}
