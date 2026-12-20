//! Clip selection and CPU pose samples use the installed rig without a map or GPU.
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

// Both orientations must keep feet planted while the loose prop changes hands.
#[test]
fn feltling_floor_pickup_fits_turned_and_rolled_bells_with_planted_feet() -> Result<(), String> {
    use crate::engine::{entities::carry::floor_bell_grip_target, physics::ItemPose};
    use glam::{EulerRot, Mat4, Quat, Vec3};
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
    let mut animator = sample()?;
    let feet =
        |pose: &super::CharacterAnimator| ["foot.L", "foot.R"].map(|name| pose.node_global(name));
    let before = feet(&animator);
    assert!(before.iter().all(Option::is_some), "missing foot joints");
    // Local hand socket in the rig's coordinate system.
    let [x, y, z] = [-123.0_f32, -3.0, -12.5].map(f32::to_radians);
    let grip = Mat4::from_rotation_translation(
        Quat::from_euler(EulerRot::XYZ, x, y, z),
        Vec3::new(0.074, 0.091, 0.016),
    );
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
    assert_eq!(feet(&animator), before, "the approach displaced the feet");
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

    // Roll a strap upside down directly in front of the actor. The original
    // socket now points through the floor, but the underside remains reachable.
    let loose = ItemPose {
        position: Vec3::new(0.0, 0.022, 0.23),
        rotation: Quat::from_rotation_x(1.0).mul_quat(Quat::from_rotation_z(std::f32::consts::PI)),
    };
    let original = Mat4::from_rotation_translation(loose.rotation, loose.position);
    assert!(
        sample()?
            .fit_feltling_bell_reach(grip, original, 1.0)
            .is_some_and(|error| error > 0.02),
        "the upright grip is unreachable on the inverted strap"
    );
    let mut rolled = sample()?;
    assert!(
        rolled
            .fit_feltling_bell_reach(grip, floor_bell_grip_target(loose), 1.0)
            .is_some_and(|error| error < 0.002),
        "the exposed underside must admit both wrists"
    );
    assert_eq!(feet(&rolled), before, "the rolled strap displaced the feet");
    for hand in ["hand.R", "hand.L"] {
        let wrist_height = rolled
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
