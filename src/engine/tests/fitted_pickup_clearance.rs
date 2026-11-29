//! The fitted catalog colliders clear real gaps without losing the nearby solid.

use glam::{Quat, Vec3};
use rapier3d::parry::query::PointQuery;
use rapier3d::parry::shape::TriMesh;

use crate::engine::assets::AssetCatalog;
use crate::engine::physics::{
    BodyMotion, FIXED_STEP, HOLD_DISTANCE, ItemWorld, PhysicsDef, PlayerContext, ShapeDef,
};
use crate::engine::props::PropAssets;

use super::{add, model_shape, scaled, subtract, vector};

const SHIFT: f32 = 0.18;
const PROBE_RADIUS: f32 = 0.012;

fn move_toward_probe(
    profile: &PhysicsDef,
    bounds: (Vec3, Vec3),
    rotation: Quat,
    scale: f32,
    probe: Vec3,
) -> Result<f32, String> {
    let (_, body_offset, radius) = model_shape(profile, bounds, scale)?;
    let mut player = PlayerContext {
        feet: Vec3::ZERO,
        eye: Vec3::new(0.0, 1.72, 0.0),
        half: 0.40,
        height: 1.8,
        yaw: 0.0,
        view: Vec3::NEG_Z,
        active: true,
    };
    let goal = add(
        player.eye,
        scaled(player.view, HOLD_DISTANCE.max(radius.mul_add(1.0, 0.45))),
    );
    let start = add(goal, scaled(player.view, 0.2));
    let mut world = ItemWorld::default();
    world.spawn_authored_oriented(
        1,
        profile,
        bounds,
        subtract(start, rotation.mul_vec3(body_offset)),
        rotation,
        scale,
    )?;
    world.sync_context(player, &[]);
    let (min, max) = world.body_bounds(1).ok_or("no test body bounds")?;
    let aim = [0.5, 0.25, 0.75, 0.10, 0.90]
        .into_iter()
        .flat_map(|x| {
            [0.5, 0.25, 0.75, 0.10, 0.90].into_iter().map(move |y| {
                subtract(
                    Vec3::new(min.lerp(max, x).x, min.lerp(max, y).y, start.z),
                    player.eye,
                )
            })
        })
        .find(|aim| world.nearest_pickup(player.eye, *aim) == Some(1))
        .ok_or("no surface in pickup reach")?;
    assert!(world.pickup(1, player.eye, aim, player.yaw));
    for _ in 0_u8..100 {
        world.step(FIXED_STEP, player, &[]);
    }
    assert!(world.body_center(1).ok_or("lost held body")?.distance(goal) < 0.005);
    let half = Vec3::splat(PROBE_RADIUS);
    let travel = scaled(Vec3::X, SHIFT);
    world.install_fixed_shape_oriented(
        &PhysicsDef {
            motion: BodyMotion::Fixed,
            shape: Some(ShapeDef::Sphere {
                radius: PROBE_RADIUS,
            }),
            ..PhysicsDef::default()
        },
        (scaled(half, -1.0), half),
        add(
            subtract(goal, rotation.mul_vec3(body_offset)),
            add(travel, probe),
        ),
        Quat::IDENTITY,
        1.0,
    )?;
    for i in 1_u8..=24 {
        let x = SHIFT * f32::from(i) / 24.0;
        player.feet.x = x;
        player.eye.x = x;
        world.step(FIXED_STEP, player, &[]);
    }
    for _ in 0_u8..70 {
        world.step(FIXED_STEP, player, &[]);
    }
    Ok(world
        .body_center(1)
        .ok_or("lost held prop")?
        .distance(add(goal, travel)))
}

#[test]
fn fitted_props_clear_mesh_gaps_but_still_block_at_real_surfaces() -> Result<(), String> {
    let catalog = AssetCatalog::load_default();
    let mut props = PropAssets::load_default();
    for (id, scale, rotation, gap, contact) in [
        (
            "pool:pool_potted_plant",
            1.35,
            Quat::from_rotation_y(0.65),
            Vec3::new(0.486_774, 1.137_948, 0.025_214),
            Vec3::new(-0.005_065, 1.105_162, 0.161_297),
        ),
        (
            "core:washer_drum",
            1.0,
            Quat::from_rotation_z(-std::f32::consts::FRAC_PI_2),
            Vec3::new(0.282, 0.0, 0.0),
            Vec3::new(0.036, 0.0, 0.0),
        ),
        (
            "janitor:wet_floor_sign",
            1.0,
            Quat::IDENTITY,
            Vec3::new(0.1345, 0.012_208, 0.0),
            Vec3::new(0.134_720, 0.029_443, -0.136_886),
        ),
        (
            "home:cushion",
            1.0,
            Quat::IDENTITY,
            Vec3::new(0.158, 0.0064, 0.0552),
            Vec3::new(0.099_743, 0.015_435, 0.038_965),
        ),
    ] {
        let entry = catalog.get(id).ok_or("missing catalog prop")?;
        let asset = props.resolve(entry.model.as_deref().ok_or("missing prop path")?)?;
        let model = &asset.model;
        let (min, max) = model.bounds().ok_or("missing render geometry")?;
        let bounds = (Vec3::from_array(min), Vec3::from_array(max));
        let triangles = model
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|triangle| triangle.map(u32::from))
            .collect();
        let mesh = TriMesh::new(
            model
                .vertices
                .iter()
                .map(|v| vector(rotation * Vec3::from_array(v.pos) * scale))
                .collect(),
            triangles,
        )
        .map_err(|error| error.to_string())?;
        let visible_gap = |probe: Vec3| {
            (0_u8..=32)
                .map(|step| {
                    let t = SHIFT * f32::from(step) / 32.0;
                    mesh.distance_to_local_point(vector(probe + Vec3::X * t), false)
                })
                .fold(f32::INFINITY, f32::min)
                - PROBE_RADIUS
        };
        // Distance to a mesh is 1-Lipschitz. Half a sample step gives a
        // conservative lower bound for the entire continuous clear path.
        assert!(visible_gap(gap) - SHIFT / 64.0 > 0.02, "{id}");
        assert!(visible_gap(contact) < 0.0, "{id}");
        let profile = entry.physics.as_ref().ok_or("missing pickup profile")?;
        let clear = move_toward_probe(profile, bounds, rotation, scale, gap)?;
        let blocked = move_toward_probe(profile, bounds, rotation, scale, contact)?;
        assert!(clear < 0.005 && blocked > 0.02, "{id}: {clear}, {blocked}");
    }
    Ok(())
}

#[test]
fn saved_pickup_default_gets_fitted_without_overriding_other_physics() -> Result<(), String> {
    let catalog = AssetCatalog::load_default();
    let entry = catalog
        .get("pool:pool_potted_plant")
        .ok_or("missing planter")?;
    let original = PhysicsDef {
        motion: BodyMotion::Dynamic,
        shape: Some(ShapeDef::Cuboid {
            half_extents: [0.294_082, 0.430_064, 0.280_835],
        }),
        pickup: true,
        mass_kg: 7.1,
        friction: 0.7,
        reset_group: Some("keep_placement_settings".to_owned()),
        ..PhysicsDef::default()
    };
    let fitted = entry.fitted_pickup_physics(&original);
    let mut expected = original.clone();
    expected.shape = entry.physics.as_ref().ok_or("missing fit")?.shape.clone();
    assert_ne!(original.shape, expected.shape);
    assert_eq!(*fitted, expected);
    for distinct in [
        PhysicsDef {
            shape: Some(ShapeDef::Sphere { radius: 0.2 }),
            ..original.clone()
        },
        PhysicsDef {
            motion: BodyMotion::Fixed,
            pickup: false,
            ..original
        },
    ] {
        assert!(matches!(
            entry.fitted_pickup_physics(&distinct),
            std::borrow::Cow::Borrowed(_)
        ));
    }
    Ok(())
}
