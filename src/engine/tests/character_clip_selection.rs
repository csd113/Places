//! Reordered pose-library regression: no assets, GPU or map bake.
//! Carry clips must not replace the original neutral idle/walk interfaces.

use super::{AIRBORNE, ClipPlayer, CueState, IDLE, WALKING, neutral_idle_clip};
use crate::engine::gltf::PropAnimation;

#[test]
fn task_clips_do_not_replace_neutral_standing_and_walking() -> Result<(), String> {
    let animations: Vec<_> = [
        "carry_idle",
        "carry_walk",
        "pose_stand",
        "run",
        "walk",
        "sit_down_chair",
        "jump",
    ]
    .into_iter()
    .map(|name| PropAnimation {
        name: name.to_string(),
        duration: 1.0,
        channels: Vec::new(),
        looped: true,
        reference_speed_mps: None,
        kind: None,
    })
    .collect();
    let player = ClipPlayer::new(&animations, 0).ok_or("missing clip player")?;
    assert_eq!(player.state_clip.get(IDLE), Some(&2));
    assert_eq!(player.state_clip.get(WALKING), Some(&4));
    assert_eq!(
        player.state_clip.get(AIRBORNE),
        Some(&6),
        "a chair transition is an explicit cue"
    );
    assert_eq!(
        neutral_idle_clip(
            animations
                .iter()
                .enumerate()
                .map(|(index, clip)| (index, clip.name.as_str()))
        ),
        Some(2),
        "the explicit Idle cue uses the same neutral standing fallback"
    );
    assert_eq!(
        neutral_idle_clip([(2, "pose_stand"), (9, "IDLE")].into_iter()),
        Some(9),
        "a literal idle keeps its established case-insensitive precedence"
    );
    let partial = animations.get(..2).ok_or("missing partial fixture")?;
    let legacy = ClipPlayer::new(partial, 0).ok_or("missing partial clip player")?;
    assert_eq!(legacy.state_clip.get(IDLE), Some(&0));
    assert_eq!(legacy.state_clip.get(WALKING), Some(&1));
    Ok(())
}

// The shipping Feltling used to jump whenever an idle cue selected clip zero.
// One installed rig and four CPU samples cover the real bind and transitions.
#[test]
fn feltling_relaxed_idle_is_selected_at_start_and_after_walk() -> Result<(), String> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut assets = crate::engine::props::PropAssets::with_root(root);
    let asset = assets.resolve(crate::engine::props::feltling_carry::BASE_MODEL)?;
    let mut animator = super::CharacterAnimator::new(&asset.model).ok_or("missing Feltling rig")?;
    let idle = animator
        .clip_index("idle_relaxed")
        .ok_or("missing relaxed idle")?;
    let jump = animator
        .clip_index("Excited_Jumping")
        .ok_or("missing attention jump")?;
    assert_ne!(idle, jump, "orphaned idle must not reuse the jump");
    assert_eq!(
        animator
            .clips
            .as_ref()
            .and_then(|player| player.state_clip.get(IDLE)),
        Some(&idle),
        "startup selects the same neutral clip as Idle"
    );
    for (cue, expected) in [
        (super::PoseCue::Idle, idle),
        (
            super::PoseCue::Walk { speed_mps: 0.2 },
            animator.clip_index("Walk").ok_or("missing walk")?,
        ),
        (super::PoseCue::Idle, idle),
        (
            super::PoseCue::Clip {
                name: "Excited_Jumping".into(),
                once: true,
                paused: false,
            },
            jump,
        ),
    ] {
        assert!(
            animator.update_cued(0.1, &cue),
            "the cue samples a new displayed pose"
        );
        assert_eq!(
            animator.cue.as_ref().map(|state| state.clip),
            Some(expected),
            "neutral idle, walk and intentional jump resolve to their respective clips"
        );
    }
    assert_eq!(
        neutral_idle_clip([(1, "idle_relaxed"), (2, "pose_stand")].into_iter()),
        Some(2),
        "the mannequin keeps its established neutral pose"
    );
    Ok(())
}

// A loose bell can be rotated relative to the reach clip. The two actual
// arm chains must reach its strap without lengthening either arm or moving
// the planted feet. Sample only one contact pose, with no rendering or map.
#[test]
fn feltling_floor_pickup_fits_a_turned_bell_with_planted_feet() -> Result<(), String> {
    use glam::{Mat4, Quat, Vec3};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut assets = crate::engine::props::PropAssets::with_root(root);
    let asset = assets.resolve(crate::engine::props::feltling_carry::BASE_MODEL)?;
    let mut animator = super::CharacterAnimator::new(&asset.model).ok_or("missing Feltling rig")?;
    assert!(
        animator.sample_fraction("pick_up_floor", 0.5),
        "floor contact clip plays"
    );
    let before = animator.named_globals();
    let grip = stocking_grip();
    let (_, upright, _) = animator
        .node_global("hand.R")
        .ok_or("missing right hand")?
        .mul_mat4(&grip)
        .to_scale_rotation_translation();
    let item = Mat4::from_rotation_translation(
        Quat::from_rotation_y(std::f32::consts::PI + 0.17).mul_quat(upright),
        Vec3::new(0.002, -0.004, 0.247),
    );
    assert!(
        animator
            .fit_feltling_bell_reach(grip, item, 1.0)
            .is_some_and(|error| error < 0.002),
        "both arms reach the loose bell"
    );
    let contact = animator
        .node_global("hand.R")
        .ok_or("missing right contact hand")?
        .mul_mat4(&grip)
        .transform_point3(Vec3::ZERO);
    assert!(
        contact.distance(item.transform_point3(Vec3::ZERO)) < 0.002,
        "the ownership socket aligns to the actual prop before transfer"
    );
    for foot in ["foot.L", "foot.R"] {
        let baseline = before
            .iter()
            .find_map(|(name, pose)| (name == foot).then_some(*pose));
        assert_eq!(
            animator.node_global(foot),
            baseline,
            "the approach does not move a planted foot"
        );
    }
    animator.begin_bell_lift();
    let hold = super::PoseCue::Clip {
        name: "carry_walk".into(),
        once: false,
        paused: false,
    };
    assert!(
        animator.update_cued(1.0 / 120.0, &hold),
        "the first held frame is sampled"
    );
    let lifted = animator
        .node_global("hand.R")
        .ok_or("missing hand during lift")?
        .mul_mat4(&grip)
        .transform_point3(Vec3::ZERO);
    assert!(
        lifted.distance(contact) < 0.015,
        "ownership transfer and the first held frame keep the bell continuous"
    );
    Ok(())
}

fn stocking_grip() -> glam::Mat4 {
    use glam::{EulerRot, Mat4, Quat, Vec3};
    let [x, y, z] = [-123.296_78_f32, -2.966_585_9, -12.500_658].map(f32::to_radians);
    Mat4::from_rotation_translation(
        Quat::from_euler(EulerRot::XYZ, x, y, z),
        Vec3::new(0.074_187_92, 0.090_644_33, 0.015_757_358),
    )
}

// The recorded Mall roll points the old grip under the floor. Two CPU samples
// of the stock rig check that the exposed leather restores the two-wrist fit.
#[test]
fn feltling_floor_pickup_reaches_the_underside_of_a_rolled_strap() -> Result<(), String> {
    use crate::engine::{entities::carry::floor_bell_grip_target, physics::ItemPose};
    use glam::{Mat4, Quat, Vec3};

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut assets = crate::engine::props::PropAssets::with_root(root);
    let asset = assets.resolve(crate::engine::props::feltling_carry::BASE_MODEL)?;
    let sample = || {
        let mut animator =
            super::CharacterAnimator::new(&asset.model).ok_or("missing Feltling rig")?;
        if !animator.sample_fraction("pick_up_floor", 0.5) {
            return Err("missing floor contact sample");
        }
        Ok(animator)
    };

    let loose = ItemPose {
        position: Vec3::new(-6.914_682_4, 3.521_715_4, 21.654_627),
        rotation: Quat::from_xyzw(0.764_094, -0.239_621, 0.427_433, 0.419_574).normalize(),
    };
    let feet = Vec3::new(-7.13, 3.5, 21.735);
    let toward = loose.position - feet;
    let actor =
        Mat4::from_rotation_translation(Quat::from_rotation_y(toward.x.atan2(toward.z)), feet)
            .inverse();
    let original = actor.mul_mat4(&Mat4::from_rotation_translation(
        loose.rotation,
        loose.position,
    ));
    let grip = stocking_grip();
    assert!(
        sample()?
            .fit_feltling_bell_reach(grip, original, 1.0)
            .is_some_and(|error| error > 0.02),
        "the recorded roll makes the upright grip unreachable"
    );
    let mut animator = sample()?;
    let right_foot = animator.node_global("foot.R");
    let left_foot = animator.node_global("foot.L");
    let target = actor.mul_mat4(&floor_bell_grip_target(loose));
    assert!(
        animator
            .fit_feltling_bell_reach(grip, target, 1.0)
            .is_some_and(|error| error < 0.002),
        "the exposed underside must admit both wrists"
    );
    assert_eq!(animator.node_global("foot.R"), right_foot);
    assert_eq!(animator.node_global("foot.L"), left_foot);
    for hand in ["hand.R", "hand.L"] {
        let wrist_height = animator
            .node_global(hand)
            .ok_or("missing fitted wrist")?
            .w_axis
            .y;
        assert!(wrist_height > 0.0, "{hand} stays above the floor");
    }
    Ok(())
}

#[test]
fn zero_duration_pose_and_one_shot_clocks_remain_bounded() {
    // A looped HOLD pose must not accumulate an unbounded unused clock;
    // a real one-shot must finish exactly once and retain its final time.
    let mut cue = CueState {
        clip: 0,
        time: 0.0,
        once: false,
        paused: false,
        finished: false,
        scrub: None,
    };
    assert!(!cue.advance(100_000.0, 2.0, 0.0));
    assert_eq!(cue.time, 0.0);
    cue.once = true;
    assert!(cue.advance(10.0, 1.5, 4.0));
    assert_eq!(cue.time, 4.0);
    assert!(!cue.advance(10.0, 1.5, 4.0));
    assert_eq!(cue.time, 4.0);
    cue.once = false;
    assert!(!cue.advance(0.5, 1.0, 4.0));
    assert_eq!(cue.time, 0.5);
}

// A real skim can intersect the sloped seabed even if both placement centers
// are in water. Sample the actual 1.2 s swim and both installed skin poses at
// >=120 Hz using native transforms and surfaces. One small GLB, no bake/GPU.
#[test]
fn shipped_content_beach_fish_poses_clear_seabed_and_waterline() -> Result<(), String> {
    use super::CharacterAnimator;
    use crate::engine::level::{LevelDef, LevelSurfaces};
    use glam::Vec3;

    let beach = LevelDef::from_json(include_str!(
        "../../../maps/projects/environments/levels/beach.json"
    ))
    .map_err(|error| error.to_string())?;
    let surfaces = LevelSurfaces::new(&beach);
    let model = crate::engine::gltf::parse_glb(include_bytes!(
        "../../../assets/entities/beach_fish/model/beach_fish.glb"
    ))
    .map_err(|error| error.to_string())?;
    let mut animator = CharacterAnimator::new(&model).ok_or("swim animator is missing")?;
    let frames = animator
        .clip_duration("swim")
        .ok_or("authored swim clip is missing")?
        .mul_add(120.0_f32, 0.0_f32)
        .ceil();
    assert!(
        (1.0..=480.0).contains(&frames),
        "the bounded fixture must sample an actual swim cycle"
    );
    let placements = beach
        .props
        .iter()
        .filter(|prop| prop.model == "beach:fish")
        .map(|prop| {
            let id = prop.id.as_deref().ok_or("authored fish lacks an ID")?;
            let origin = surfaces
                .floor_y_at(prop.x, prop.z)
                .ok_or_else(|| format!("{id} has no authored floor"))?;
            Ok((id, prop.placement_matrix(origin)))
        })
        .collect::<Result<Vec<_>, String>>()?;
    assert_eq!(
        placements.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        ["shallows_fish", "shallows_fish_pair"],
        "both authored fish are covered"
    );
    assert!(
        !model.vertices.is_empty(),
        "must sample the actual fish mesh"
    );
    assert_eq!(
        model.vertices.len(),
        model.joints.len(),
        "every vertex needs joint slots"
    );
    assert_eq!(
        model.vertices.len(),
        model.weights.len(),
        "every vertex needs skin weights"
    );
    for frame in (0_u16..=480)
        .map(f32::from)
        .take_while(|frame| *frame <= frames)
    {
        let _sample = animator.sample_fraction("swim", frame.mul_add(frames.recip(), 0.0));
        for ((vertex, joints), weights) in
            model.vertices.iter().zip(&model.joints).zip(&model.weights)
        {
            let pose = Vec3::from_array(animator.skin_position(*joints, *weights, vertex.pos));
            for (id, placement) in &placements {
                let point = placement.transform_point3(pose);
                let floor = surfaces
                    .floor_y_at(point.x, point.z)
                    .ok_or_else(|| format!("{id} has no supporting seabed at {point:?}"))?;
                let water = beach
                    .water
                    .iter()
                    .rev()
                    .find(|volume| volume.swimming && volume.contains(point.x, point.z))
                    .ok_or_else(|| format!("{id} swims out of water at {point:?}"))?;
                assert!(
                    point.y >= floor.mul_add(1.0, 0.02)
                        && point.y.mul_add(1.0, 0.02) <= water.surface_y,
                    "{id} swim frame {frame} clips the seabed or waterline: {point:?}"
                );
            }
        }
    }
    Ok(())
}
