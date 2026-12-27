//! Tiny checked prop record and live occupants. No files, GPU or full project.
use super::{Ledger, Traveller, Visit};
use crate::engine::{
    entities::EntityWorld,
    level::LevelDef,
    loader::{LevelEntry, LevelSourceType, LoadedLevel, PropCatalog},
    materials::MaterialTable,
    package::props,
    props::PropAssets,
    render::{self, LevelBuild},
};
use glam::{Quat, Vec3};
use std::sync::Arc;

#[derive(Clone, Copy)]
enum Order {
    CargoFirst,
    CargoBetween,
}

fn prepare(order: Order) -> Result<(LoadedLevel, Arc<LevelBuild>, Traveller), String> {
    let mut level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"home","name":"Home",
        "spawn":{"x":1,"z":1},"rooms":[{"width":9,"depth":8,"height":3}],
        "ceiling_lights":[{"x":3,"z":3,"fixture":"core:fluorescent_panel_01","id":"lamp","switchable":true}],
        "props":[
            {"id":"box","x":2,"z":3,"model":"core:crate","solid":false,"physics":{"motion":"dynamic","pickup":true}},
            {"x":4,"z":4,"model":"laboratory:indicator","lights":[{"shape":"point","offset":[0,1,0]}],"components":[{"component":"light","enabled":false,"switchable":true,"emission_scale":0.25}]},
            {"id":"second","x":7,"z":4,"model":"laboratory:indicator","lights":[{"shape":"point","offset":[0,1,0]}],"components":[{"component":"light","enabled":true,"switchable":true,"emission_scale":1.75}]}
        ]
    }"#).map_err(|e| e.to_string())?;
    if matches!(order, Order::CargoBetween) {
        level.ceiling_lights.clear();
        let [item, lamp, _] = level.props.as_mut_slice() else {
            return Err("missing prop".into());
        };
        std::mem::swap(item, lamp);
    }
    crate::engine::loader::validate_level(&level)?;
    let catalog = Arc::new(PropCatalog::load_default());
    let materials = MaterialTable::logical(&level, catalog.assets(), None);
    let mut assets = PropAssets::load_default();
    let mut build =
        render::prepare_compiled_level_geometry(&level, &catalog, &mut assets, &materials)?;
    let original = props::write_props(&build.batches)?;
    build.batches = props::read_props_compact(&original)?;
    for batch in &mut build.batches {
        batch
            .textures
            .clone_from(&assets.resolve(&batch.model)?.model.textures);
    }
    let rider = Traveller {
        id: "passenger".into(),
        origin_level: level.id.clone(),
        origin_id: "box".into(),
        host: "away".into(),
        definition: level
            .props
            .iter()
            .find(|prop| prop.is_physics_movable())
            .ok_or("cargo")?
            .clone(),
        position: Vec3::new(2.0, 0.0, 3.0),
        orientation: Quat::IDENTITY,
        state: EntityWorld::from_level(&level).passenger_record("box")?,
        physical: None,
    };
    let entry = LevelEntry {
        id: level.id.clone(),
        name: level.name.clone(),
        author: String::new(),
        source_type: LevelSourceType::Installed,
        path: std::path::PathBuf::new(),
        retained_file: None,
    };
    Ok((
        LoadedLevel {
            project_id: None,
            project_map_name: None,
            package_identity: None,
            catalog,
            level,
            materials,
            light_sheets: Vec::new(),
            entry,
        },
        Arc::new(build),
        rider,
    ))
}

fn visit(rider: &Traveller, host: &str) -> Visit {
    let mut passenger = rider.clone();
    passenger.host = host.into();
    Visit {
        ledger: Ledger {
            entries: vec![passenger],
            ..Ledger::default()
        },
        transfer: None,
    }
}

fn indicators(build: &LevelBuild) -> Vec<u32> {
    let mut batches: Vec<_> = build
        .batches
        .iter()
        .filter(|batch| batch.model.ends_with("/indicator.glb"))
        .collect();
    // Resolve the physical left and right panels independently of owner order.
    batches.sort_by(|a, b| a.bounds.min[0].total_cmp(&b.bounds.min[0]));
    batches
        .iter()
        .filter_map(|batch| batch.light_control)
        .collect()
}

fn check_live_bulbs(level: &LevelDef, build: &LevelBuild) -> Result<(), String> {
    use crate::engine::{
        level::ActionDef,
        lighting::{Emitter, Sources},
    };
    let mut world = EntityWorld::from_level(level);
    let mut installed = Sources::resolve(level, &build.placement);
    let check = |sources: &Sources, left: bool, right: bool| -> Result<(), String> {
        for (x, owner, powered) in [(4.0_f32, 1_u32, left), (7.0, 2, right)] {
            let bulb = sources
                .lights
                .iter()
                .find(|light| {
                    matches!(light.emitter,Emitter::Local(local)
                if (local.source.position[0]-x).abs()<1.0e-5)
                })
                .ok_or("missing attached bulb")?;
            assert_eq!(bulb.owner_tag(), owner.saturating_add(1), "bulb at X={x}");
            assert_eq!(bulb.active(), powered, "powered at X={x}");
        }
        Ok(())
    };
    check(&installed, false, true)?;
    let _initial = world.take_light_toggles();
    for (index, x, on) in [(1_usize, 4.0_f32, true), (2, 7.0, false)] {
        let slot = level
            .props
            .iter()
            .position(|p| (p.x - x).abs() < 1.0e-5)
            .ok_or("lamp slot")?;
        let target = level
            .prop_instance_ids()
            .get(slot)
            .cloned()
            .ok_or("lamp id")?;
        let report = world.dispatch_actions(
            &[ActionDef::SetLight {
                target: Some(target),
                on,
            }],
            None,
        );
        assert_eq!(report.unsupported, 0);
        assert_eq!(world.take_light_toggles(), vec![(index, on)]);
        assert!(installed.set_enabled(index, on).is_some());
        check(&installed, true, index == 1)?;
    }
    let mut refreshed = Sources::resolve(level, &build.placement);
    for (owner, on) in world.light_states() {
        let _area = refreshed.set_enabled(owner, on);
    }
    check(&refreshed, true, false)
}

#[test]
fn both_indicators_keep_their_own_controls_on_return_and_refresh() -> Result<(), String> {
    let (original, stored, rider) = prepare(Order::CargoFirst)?;
    assert_eq!(
        indicators(&stored),
        [2, 3],
        "one fixture precedes a traveller and two controlled models"
    );
    let owners = super::VisitOwners::capture(&original.level, &original.catalog)?;
    let expected = radiance(&original, &stored)?;
    let first = expected.get(&2).ok_or("dark indicator")?;
    let second = expected.get(&3).ok_or("bright indicator")?;
    assert!(
        first
            .iter()
            .zip(second)
            .any(|(&a, &b)| f32::from_bits(a) > 0.0
                && (f32::from_bits(b) / f32::from_bits(a) - 7.0).abs() < 1.0e-4),
        "distinct authored scales 0.25 and 1.75 reach ray materials: {expected:?}"
    );
    let mut loaded = original;
    for (host, retained) in [
        ("away", false),
        ("away", true),
        ("home", false),
        ("home", true),
    ] {
        let request = visit(&rider, host);
        let _ledger = if retained {
            request.refresh(&mut loaded.level, &loaded.catalog)?
        } else {
            request.apply(&mut loaded.level, &loaded.catalog)?
        };
        crate::engine::loader::validate_level(&loaded.level)?;
        let build = owners.visit_build(&loaded.level, &loaded.catalog, &stored)?;
        let rays = radiance(&loaded, &build)?;
        check_live_bulbs(&loaded.level, &build)?;
        assert_eq!(
            rays.get(&1),
            Some(first),
            "first strip keeps its emission on {host}"
        );
        assert_eq!(
            rays.get(&2),
            Some(second),
            "second strip keeps its emission on {host}"
        );
        assert!(
            !rays.contains_key(&3),
            "no emission inherited by the returned box"
        );
        let states = EntityWorld::from_level(&loaded.level).light_states();
        assert!(
            states.contains(&(1, false)) && states.contains(&(2, true)),
            "live controller order {states:?}"
        );
        assert_eq!(
            indicators(&build),
            [1, 2],
            "live draw owners when box is at {host}"
        );
        assert_eq!(
            indicators(&stored),
            [2, 3],
            "package controls stay immutable"
        );
        assert!(
            Arc::ptr_eq(&build.mesh, &stored.mesh)
                && build
                    .batches
                    .iter()
                    .zip(&stored.batches)
                    .all(|(active, source)| {
                        Arc::ptr_eq(&active.indices, &source.indices)
                            && active.vertices.identity() == source.vertices.identity()
                    }),
            "preserve installed mesh and shared index and vertex allocations"
        );
    }
    Ok(())
}

/// Read the live owner and radiance from the real coverage rows, addressed
/// by each triangle. The two indicators share an art file but differ in scale.
fn radiance(
    loaded: &LoadedLevel,
    build: &LevelBuild,
) -> Result<std::collections::BTreeMap<u32, [u32; 3]>, String> {
    let geometry = render::PreparedGeometry::new(loaded, build, false)?;
    let mesh = geometry.transport.trace_mesh(32_u64 * 1024 * 1024)?;
    let &[_, first, count, _] = mesh.rows.first().ok_or("trace header")?;
    let mut result = std::collections::BTreeMap::new();
    for face in mesh
        .rows
        .get(usize::try_from(first).map_err(|e| e.to_string())?..)
        .ok_or("trace triangles")?
        .as_chunks::<4>()
        .0
        .iter()
        .take(usize::try_from(count).map_err(|e| e.to_string())?)
    {
        let &[x, _, _, coverage] = face.first().ok_or("face")?;
        if coverage < 2 {
            continue;
        }
        let slot = usize::try_from(coverage).map_err(|e| e.to_string())?;
        let &[_, _, _, flags] = mesh.rows.get(slot).ok_or("coverage")?;
        if flags & 8 != 0 {
            let &[r, g, b, id] = mesh.rows.get(slot.saturating_add(4)).ok_or("emission")?;
            if usize::try_from(id).is_ok_and(|index| index >= loaded.level.ceiling_lights.len()) {
                let owner = usize::try_from(id)
                    .map_err(|e| e.to_string())?
                    .saturating_sub(loaded.level.ceiling_lights.len());
                let prop = loaded.level.props.get(owner).ok_or("emitter ordinal")?;
                assert!(
                    (f32::from_bits(x) - prop.x).abs() < 0.5,
                    "controller {id} at X={} drives a triangle at X={}",
                    prop.x,
                    f32::from_bits(x)
                );
                let _old = result.insert(id, [r, g, b]);
            }
        }
    }
    Ok(result)
}

#[test]
fn unaffected_visits_share_the_build_and_invalid_transfers_fail_closed() -> Result<(), String> {
    let (original, stored, rider) = prepare(Order::CargoFirst)?;
    let owners = super::VisitOwners::capture(&original.level, &original.catalog)?;
    let mut unchanged = original.level.clone();
    let no_cargo = Visit {
        ledger: Ledger::default(),
        transfer: None,
    };
    let _ledger = no_cargo.apply(&mut unchanged, &original.catalog)?;
    assert!(
        Arc::ptr_eq(
            &owners.visit_build(&unchanged, &original.catalog, &stored)?,
            &stored
        ),
        "no metadata duplication on a normal visit"
    );
    let mut wired = rider.clone();
    wired.definition = original.level.props.last().ok_or("fixed item")?.clone();
    let ids = unchanged.prop_instance_ids();
    assert!(
        visit(&wired, "home")
            .apply(&mut unchanged, &original.catalog)
            .is_err(),
        "a controller must never travel"
    );
    let mut refused = visit(&rider, "away");
    refused.transfer = Some(super::Transfer {
        from: crate::engine::elevator::CabinFrame {
            origin: Vec3::ZERO,
            rotation_degrees: 90.0,
        },
        arrival: "missing".into(),
        selected: vec![rider.id.clone()],
    });
    assert!(
        refused.apply(&mut unchanged, &original.catalog).is_err(),
        "a missing cabin must refuse the transfer"
    );
    assert_eq!(unchanged.prop_instance_ids(), ids);
    let mut missing = rider;
    missing.origin_id = "second".into();
    let _damaged = visit(&missing, "away").apply(&mut unchanged, &original.catalog)?;
    assert!(
        owners
            .visit_build(&unchanged, &original.catalog, &stored)
            .is_err(),
        "never remap a missing owner to another prop"
    );
    let mut invalid = stored;
    Arc::get_mut(&mut invalid)
        .ok_or("record should be unique")?
        .batches
        .first_mut()
        .ok_or("batch")?
        .light_control = Some(1);
    assert!(
        owners
            .visit_build(&original.level, &original.catalog, &invalid)
            .is_err(),
        "the traveller has no controlled emission"
    );
    Ok(())
}

#[test]
fn a_controller_before_cargo_and_no_fixture_prefix_keep_slot_zero() -> Result<(), String> {
    let (mut loaded, stored, rider) = prepare(Order::CargoBetween)?;
    let owners = super::VisitOwners::capture(&loaded.level, &loaded.catalog)?;
    assert_eq!(indicators(&stored), [0, 2]);
    let before = radiance(&loaded, &stored)?;
    let _moved = visit(&rider, "away").apply(&mut loaded.level, &loaded.catalog)?;
    let active = owners.visit_build(&loaded.level, &loaded.catalog, &stored)?;
    assert_eq!(indicators(&active), [0, 1]);
    let after = radiance(&loaded, &active)?;
    assert_eq!(after.get(&0), Some(before.get(&0).ok_or("first owner")?));
    assert_eq!(after.get(&1), Some(before.get(&2).ok_or("last owner")?));
    Ok(())
}

#[test]
fn a_local_ride_keeps_running_entity_slots_on_a_graphics_change() -> Result<(), String> {
    let (mut loaded, stored, mut rider) = prepare(Order::CargoFirst)?;
    let owners = super::VisitOwners::capture(&loaded.level, &loaded.catalog)?;
    let running = EntityWorld::from_level(&loaded.level);
    let ids = loaded.level.prop_instance_ids();
    // Local travel moved live bodies in place. The Game is retained.
    rider.position = Vec3::new(6.0, 0.0, 1.5);
    let _refreshed = visit(&rider, "home").refresh(&mut loaded.level, &loaded.catalog)?;
    let build = owners.visit_build(&loaded.level, &loaded.catalog, &stored)?;
    let states = running.light_states();
    assert!(
        states.contains(&(2, false)) && states.contains(&(3, true)),
        "running owners {states:?}"
    );
    assert_eq!(
        indicators(&build),
        [2, 3],
        "existing switches must still control their matching draws"
    );
    assert_eq!(loaded.level.prop_instance_ids(), ids);
    assert!(
        loaded
            .level
            .props
            .first()
            .is_some_and(|p| (p.x - 6.0).abs() < 1.0e-5 && (p.z - 1.5).abs() < 1.0e-5),
        "retain the current passenger pose in its slot"
    );
    Ok(())
}

fn actor_trip() -> Result<(LevelDef, Traveller), String> {
    let level = LevelDef::from_json(
        r#"{
      "schema":"places-level","format_version":1,"id":"home","name":"Home",
      "spawn":{"x":1,"z":1},"rooms":[{"width":9,"depth":8,"height":3}],
      "props":[{"id":"rider","model":"mannequin","x":4,"z":4,"solid":false,"components":[
        {"component":"nav_agent","radius":0.2,"height":1.8,"speed_mps":1},
        {"component":"ai","behavior":"idler"}]}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let traveller = Traveller {
        id: "passenger".into(),
        origin_level: level.id.clone(),
        origin_id: "rider".into(),
        host: "away".into(),
        definition: level.props.first().ok_or("actor")?.clone(),
        position: Vec3::new(5.0, 0.0, 5.0),
        orientation: Quat::IDENTITY,
        state: EntityWorld::from_level(&level).passenger_record("rider")?,
        physical: None,
    };
    Ok((level, traveller))
}

pub(in crate::game::app) fn incoming_actor(host: &str) -> Result<Visit, String> {
    let (_, rider) = actor_trip()?;
    Ok(visit(&rider, host))
}

#[test]
fn leaving_the_last_actor_of_a_model_does_not_restore_its_static_pose() -> Result<(), String> {
    let (mut level, rider) = actor_trip()?;
    let catalog = PropCatalog::load_default();
    let mut assets = PropAssets::load_default();
    let materials = MaterialTable::logical(&level, catalog.assets(), None);
    let path = catalog.get(&rider.definition.model).model.ok_or("model")?;
    let mut prepared =
        render::prepare_compiled_level_geometry(&level, &catalog, &mut assets, &materials)?;
    prepared.batches = props::read_props_compact(&props::write_props(&prepared.batches)?)?;
    let stored = Arc::new(prepared);
    let owners = super::VisitOwners::capture(&level, &catalog)?;
    assert!(
        stored
            .batches
            .iter()
            .any(|b| b.model == path && !b.casts_static_lighting),
        "control must contain a non-casting bind pose"
    );
    for host in ["away", "home"] {
        let _ledger = visit(&rider, host).apply(&mut level, &catalog)?;
        let characters = render::CharacterScene::spawn_characters(&level, &catalog, &mut assets);
        let active = owners.visit_build(&level, &catalog, &stored)?;
        assert_eq!(characters.character("rider").is_some(), host == "home");
        assert!(
            !active
                .batches
                .iter()
                .any(|batch| batch.model == path
                    && !characters.claimed_models().contains(&batch.model)),
            "the static batch would draw its bind pose while the actor is {host}"
        );
        assert!(
            stored.batches.iter().any(|b| b.model == path),
            "preserve original"
        );
    }
    Ok(())
}

#[test]
fn a_carried_actor_keeps_its_receiver_across_destination_asset_eviction() -> Result<(), String> {
    let (mut destination, rider) = actor_trip()?;
    destination.id = "away".into();
    destination.props.clear();
    let catalog = PropCatalog::load_default();
    let mut assets = PropAssets::load_default();
    let _ledger = visit(&rider, "away").apply(&mut destination, &catalog)?;
    let mut previous =
        render::CharacterScene::spawn_characters(&destination, &catalog, &mut assets);
    let identity = previous
        .character("passenger")
        .ok_or("carried actor")?
        .blood_identity();
    // This member did not author a mannequin. Its dependency list is
    // still empty after transport, on both cold and retained loads.
    assets.synchronize_dependencies(&[]);
    let _refreshed = visit(&rider, "away").refresh(&mut destination, &catalog)?;
    let mut next = render::CharacterScene::spawn_characters(&destination, &catalog, &mut assets);
    next.inherit_playback_from(&mut previous);
    assert_eq!(
        next.character("passenger")
            .ok_or("reloaded actor")?
            .blood_identity(),
        identity
    );
    destination.props.first_mut().ok_or("actor")?.model = "sheet-ghost".into();
    let mut changed = render::CharacterScene::spawn_characters(&destination, &catalog, &mut assets);
    changed.inherit_playback_from(&mut next);
    assert_ne!(
        changed
            .character("passenger")
            .ok_or("replacement")?
            .blood_identity(),
        identity
    );
    Ok(())
}

#[test]
fn a_passenger_keeps_its_world_pose_above_a_narrow_tread() -> Result<(), String> {
    use crate::engine::package::collision::{CompiledCollision, read_collision, write_collision};
    use crate::game::app::item_runtime::PreparedItems;
    let (mut loaded, _, mut rider) = prepare(Order::CargoFirst)?;
    loaded.level.props.truncate(1);
    loaded.level.ceiling_lights.clear();
    loaded.level.rooms.first_mut().ok_or("room")?.width = 4.0;
    rider.position = Vec3::new(3.999_975, 1.25, 1.5);
    loaded.level.stairs.push(
        serde_json::from_str(r#"{"x":3.99995,"z":1,"width":4,"depth":1,"rise":0.8,"steps":4}"#)
            .map_err(|e| e.to_string())?,
    );
    let fresh = CompiledCollision::from_level(&loaded.level);
    let mut assets = PropAssets::load_default();
    let _ledger = visit(&rider, "home").apply(&mut loaded.level, &loaded.catalog)?;
    crate::engine::loader::validate_level(&loaded.level)?;
    let collision = crate::game::CollisionWorld::from_compiled(
        &loaded.level,
        read_collision(&write_collision(&fresh)?)?,
        None,
    );
    assert_eq!(
        collision
            .floor
            .height_at(rider.position.x, rider.position.z),
        Some(0.2)
    );
    let handle = collision.world.handle_of("box").ok_or("passenger")?;
    let transform = collision
        .world
        .components()
        .transforms
        .get(handle)
        .ok_or("pose")?;
    let items = PreparedItems::prepare(&loaded, &collision, &mut assets)?;
    let key = items.authored.first().ok_or("item")?.0;
    let (body, _) = items.world.body_pose_velocity(key).ok_or("body")?;
    assert!((transform.position - rider.position).length() < 1.0e-5);
    assert!(
        (body.position - rider.position).length() < 1.0e-5,
        "arrival moved the body to {:?}",
        body.position
    );
    Ok(())
}
