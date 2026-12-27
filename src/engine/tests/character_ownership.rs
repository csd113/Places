//! Two actors share one tiny synthetic rig while owning different gait inputs.
//! This catches the actual player/NPC fallback coupling, transform-only motion,
//! and explicit action precedence. No model files, textures, GPU or map bake.

use super::{Character, CharacterAnimator, CharacterScene, EntityFrame, PoseCue};
use crate::engine::gltf::{PropAnimation, PropModel, PropNode, PropSkin};
use crate::engine::props::LoadedPropAsset;
use crate::engine::scene::{LocomotionSnapshot, LocomotionState};
use crate::engine::spatial::Aabb;
use glam::{Mat4, Quat, Vec3};
use std::sync::Arc;

fn actor(id: &str, asset: Arc<LoadedPropAsset>) -> Result<Character, String> {
    let animator = CharacterAnimator::new_shared(&asset).ok_or("invalid tiny rig")?;
    Ok(Character {
        prop_index: None,
        blood_identity: super::next_blood_identity(),
        bind_bounds: super::asset_bounds(&asset),
        texture: None,
        ragdoll: super::RagdollState::Unsupported,
        authored_transform: Mat4::IDENTITY,
        pose_history: Vec::new(),
        pose_delta: 0.0,
        previous_transform: Mat4::IDENTITY,
        asset,
        transform: Mat4::IDENTITY,
        animator,
        albedo: Vec::new(),
        albedo_revision: 0,
        albedo_tint: [1.0; 3],
        balloon_color: None,
        world_bounds: Aabb::default(),
        instance_id: Some(id.into()),
        scale: 1.0,
        pose_tilt: Quat::IDENTITY,
        opacity: 1.0,
        runtime_locomotion: None,
        runtime_one_shot: None,
        runtime_frame_delta: None,
        runtime_glow: None,
        runtime_visible: true,
        shadow_only: false,
        occludes: true,
    })
}

#[test]
fn a_shadow_only_actor_is_revealed_only_by_handheld_light() -> Result<(), String> {
    let mut character = actor("silhouette", tiny_rig())?;
    assert!(character.casts_world_shadow());
    character.shadow_only = true;
    assert!(!character.is_visible());
    assert!(!character.casts_world_shadow());
    assert!(character.casts_flashlight_shadow());
    character.set_opacity(0.0);
    assert!(!character.casts_flashlight_shadow());
    character.set_opacity(1.0);
    character.shadow_only = false;
    character.occludes = false;
    assert!(character.is_visible());
    assert!(!character.casts_world_shadow());
    assert!(!character.casts_flashlight_shadow());
    character.shadow_only = true;
    assert!(character.casts_flashlight_shadow());
    Ok(())
}

// A single synthetic actor checks that runtime completion releases playback
// to movement and never emits a level animation event. No asset or GPU work.
#[test]
fn runtime_one_shot_replays_then_returns_control_to_locomotion() -> Result<(), String> {
    let mut scene = CharacterScene {
        runtime: vec![actor("player", tiny_rig())?],
        ..CharacterScene::default()
    };
    let locomotion = LocomotionSnapshot {
        state: LocomotionState::Walking,
        speed: 1.0,
    };
    assert!(
        scene.set_runtime_character_locomotion("player", locomotion),
        "the player must own current locomotion"
    );
    assert!(
        !scene.set_runtime_character_one_shot("player", Some("missing")),
        "missing clips must not fall back to another animation"
    );
    for step in [0.25, 0.125] {
        assert!(
            scene.set_runtime_character_one_shot("player", Some("walk")),
            "a fresh request can start or replay the same clip"
        );
        let _updated = scene.update(step, &[]);
        assert_eq!(
            scene
                .character("player")
                .and_then(|actor| actor.animator.active_clip_time("walk")),
            Some(step),
            "the one-shot starts from zero"
        );
    }
    assert!(
        scene.update(1.0, &[]).finished.is_empty(),
        "runtime gestures do not fire authored completion bindings"
    );
    let _updated = scene.update(0.1, &[]);
    let animator = &scene.character("player").ok_or("missing player")?.animator;
    assert!(!animator.has_pose_cue(), "the pose no longer owns playback");
    assert!(
        animator.state_weight(LocomotionState::Walking) > 0.0,
        "the current movement state resumes"
    );
    Ok(())
}

fn tiny_rig() -> Arc<LoadedPropAsset> {
    Arc::new(LoadedPropAsset {
        model_path: "tiny-rig".into(),
        model: PropModel {
            skin: Some(PropSkin {
                source_vertices: Vec::new(),
                joints: vec![0],
                inverse_bind: vec![Mat4::IDENTITY],
                nodes: vec![PropNode {
                    name: "root".into(),
                    parent: None,
                    children: Vec::new(),
                    translation: [0.0; 3],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0; 3],
                }],
                root: Some(0),
                mesh_node: None,
            }),
            animations: ["pose_stand", "walk"]
                .into_iter()
                .map(|name| PropAnimation {
                    name: name.into(),
                    duration: 1.0,
                    channels: Vec::new(),
                    looped: true,
                    reference_speed_mps: None,
                    kind: None,
                })
                .collect(),
            ..PropModel::default()
        },
    })
}

// Named combat gaits previously ignored measured speed, and exact samples
// snapped directly into swings. Two synthetic clips protect both clocks and
// the legacy collision-owned Sample contract in microseconds, without assets.
#[test]
fn combat_gait_tracks_travel_and_actions_blend_without_retiming() -> Result<(), String> {
    let mut model = tiny_rig().model.clone();
    model
        .animations
        .get_mut(1)
        .ok_or("gait")?
        .reference_speed_mps = Some(2.0);
    let mut animator = CharacterAnimator::new(&model).ok_or("animator")?;
    let gait = |speed_mps| PoseCue::Gait {
        name: "walk".into(),
        speed_mps,
    };
    assert!(animator.update_cued(0.1, &gait(3.0)));
    assert!((animator.cue.as_ref().ok_or("cue")?.time - 0.15).abs() < 0.0001);
    assert!(animator.update_cued(0.1, &gait(1.0)));
    assert!((animator.cue.as_ref().ok_or("cue")?.time - 0.2).abs() < 0.0001);
    let _updated = animator.update_cued(
        0.0,
        &PoseCue::Action {
            name: "pose_stand".into(),
            progress: 0.32,
        },
    );
    assert_eq!(animator.cue.as_ref().ok_or("action")?.time, 0.32);
    assert_eq!(animator.cue_fade, Some(0.0), "entry retains displayed pose");
    let _sampled = animator.update_cued(
        0.0,
        &PoseCue::Sample {
            name: "walk".into(),
            progress: 0.75,
        },
    );
    assert_eq!(animator.cue.as_ref().ok_or("sample")?.time, 0.75);
    assert!(animator.cue_fade.is_none(), "physics samples remain exact");
    Ok(())
}

#[test]
fn actors_own_idle_movement_and_action_independently_of_the_player() -> Result<(), String> {
    let asset = tiny_rig();
    let npc = actor("npc", Arc::clone(&asset))?;
    let mut player = actor("player", asset)?;
    assert!(Arc::ptr_eq(&npc.asset, &player.asset));
    assert!(
        Arc::ptr_eq(&npc.animator.rig, &player.animator.rig),
        "appearance-independent actors share immutable rig data"
    );
    let npc_clips = npc.animator.clips.as_ref().ok_or("NPC clips missing")?;
    let player_clips = player
        .animator
        .clips
        .as_ref()
        .ok_or("Player clips missing")?;
    assert!(
        Arc::ptr_eq(&npc_clips.clips, &player_clips.clips),
        "compiled channels are shared while playback stays independent"
    );
    player.runtime_locomotion = Some(LocomotionSnapshot {
        state: LocomotionState::Walking,
        speed: 3.0,
    });
    let mut scene = CharacterScene {
        characters: vec![npc],
        runtime: vec![player],
        ..CharacterScene::default()
    };
    let _idle_update = scene.update(0.1, &[]);
    assert!(
        scene
            .character("npc")
            .ok_or("missing NPC")?
            .animator
            .state_weight(LocomotionState::Idle)
            > 0.99,
        "a walking player must leave a stationary NPC idle"
    );
    assert!(
        scene
            .character("player")
            .ok_or("missing player")?
            .animator
            .state_weight(LocomotionState::Walking)
            > 0.0,
        "explicit player locomotion remains active"
    );
    let frame = EntityFrame {
        head_target: None,
        rigid_transform: None,
        instance_id: "npc".into(),
        transform: Some((Vec3::new(0.1, 0.0, 0.0), 0.0)),
        cue: None,
        opacity: 1.0,
        shadow_only: false,
        glow: None,
        balloon: None,
    };
    let _motion_update = scene.update(0.1, std::slice::from_ref(&frame));
    assert!(
        scene
            .character("npc")
            .ok_or("missing moving NPC")?
            .animator
            .state_weight(LocomotionState::Walking)
            > 0.0,
        "a transform-only actor follows its own displacement"
    );
    let _stop_update = scene.update(1.0, &[]);
    assert!(
        scene
            .character("npc")
            .ok_or("missing stopped NPC")?
            .animator
            .state_weight(LocomotionState::Idle)
            > 0.99,
        "an actor without further motion returns to idle"
    );
    let _action_update = scene.update(
        0.1,
        &[EntityFrame {
            head_target: None,
            cue: Some(PoseCue::Walk { speed_mps: 1.0 }),
            ..frame
        }],
    );
    assert!(
        scene
            .character("npc")
            .ok_or("missing cued NPC")?
            .animator
            .cue
            .is_some(),
        "an authored stationary action still overrides automatic idle"
    );
    Ok(())
}

// Exact single-weight normals use a per-joint inverse transpose. This tiny rig
// protects rotated/nonuniform/reflected and singular poses against the existing
// blended-weight oracle; no model decode, bake or GPU allocation is involved.
#[test]
fn rigid_and_blended_normal_caches_preserve_exact_results_across_poses() -> Result<(), String> {
    let asset = tiny_rig();
    let mut animator = CharacterAnimator::new(&asset.model).ok_or("missing rig")?;
    for scale in [
        Vec3::new(1.0, 2.0, 0.5),
        Vec3::new(-1.0, 2.0, 1.0),
        Vec3::new(-1.0, 2.0, 0.5),
        Vec3::ZERO,
        Vec3::splat(1.0e-8),
    ] {
        *animator.node_globals.first_mut().ok_or("missing root")? =
            Mat4::from_scale_rotation_translation(scale, Quat::from_rotation_z(0.7), Vec3::ZERO);
        animator.compute_deltas();
        let fast = animator.skin_normal([0; 4], [1.0, 0.0, 0.0, 0.0], [1.0, 2.0, 3.0]);
        let oracle = animator.skin_normal([0; 4], [0.5, 0.5, 0.0, 0.0], [1.0, 2.0, 3.0]);
        assert!(
            (Vec3::from_array(fast) - Vec3::from_array(oracle)).length() < 1.0e-6,
            "cached normals retain the exact inverse-transpose behavior under every pose"
        );
        let mut cache = super::SkinNormalCache::new(&animator);
        for (joints, weights) in [
            ([0; 4], [0.25, 0.75, 0.0, 0.0]),
            ([0; 4], [1.0, 0.0, 0.0, 0.0]),
            ([0; 4], [0.25, 0.75, 0.0, 0.0]),
            ([0; 4], [0.5, 0.5, 0.0, 0.0]),
            ([0, 1, 0, 0], [0.5, 0.5, 0.0, 0.0]),
            ([u16::MAX; 4], [0.5, 0.5, 0.0, 0.0]),
            ([0; 4], [0.0; 4]),
            ([0; 4], [-0.0, 0.0, 0.0, 0.0]),
            ([0; 4], [1.0e-20, 1.0e-20, 0.0, 0.0]),
        ] {
            for normal in [[1.0, 2.0, 3.0], [0.0, -1.0, 0.0], [0.0; 3]] {
                let expected = animator
                    .skin_normal(joints, weights, normal)
                    .map(f32::to_bits);
                assert_eq!(
                    cache.skin_normal(joints, weights, normal).map(f32::to_bits),
                    expected
                );
            }
        }
    }
    Ok(())
}

#[test]
fn suspended_actor_restores_current_pose_and_independent_glow() -> Result<(), String> {
    let mut scene = CharacterScene::new();
    scene.runtime.push(actor("suspended", tiny_rig())?);
    let actor = scene.runtime.first_mut().ok_or("missing actor")?;
    actor.set_opacity(0.0);
    actor.runtime_glow = Some(super::GlowCue {
        socket: None,
        offset: [0.0, 0.5, 0.0],
        color: [1.0; 3],
        intensity: 1.0,
        range: 4.0,
        fade_with_opacity: false,
    });
    actor.set_pose(Vec3::new(0.6, 0.0, 0.2), 0.7);
    actor.animator.revision = actor.animator.revision.wrapping_add(1);
    let _update = scene.update(0.0, &[]);
    assert_eq!(
        scene.dynamic_lights.len(),
        1,
        "non-fading attached light remains active"
    );
    assert_eq!(
        scene
            .dynamic_lights
            .lights()
            .first()
            .ok_or("missing light")?
            .position,
        Vec3::new(0.6, 0.5, 0.2)
    );
    let returning = scene.runtime.first_mut().ok_or("missing actor")?;
    returning.set_opacity(0.25);
    assert!(returning.casts_flashlight_shadow());
    assert!(scene.set_runtime_character_visible("suspended", false));
    let _suspended = scene.update(0.0, &[]);
    assert_eq!(scene.dynamic_lights.len(), 0);
    let hidden = scene.runtime.first_mut().ok_or("missing actor")?;
    hidden.set_pose(Vec3::new(1.2, 0.5, -0.4), 0.0);
    assert!(!hidden.casts_flashlight_shadow());
    assert!(scene.set_runtime_character_visible("suspended", true));
    let _resumed = scene.update(0.0, &[]);
    let restored = scene.runtime.first().ok_or("missing actor")?;
    assert!(restored.casts_flashlight_shadow());
    let light = scene
        .dynamic_lights
        .lights()
        .first()
        .ok_or("light not restored")?;
    assert_eq!(light.position, Vec3::new(1.2, 1.0, -0.4));
    Ok(())
}

#[test]
fn held_joint_pose_reuses_only_the_same_clip_sample_and_local_joints() -> Result<(), String> {
    let mut animator = CharacterAnimator::new_shared(&tiny_rig()).ok_or("missing rig")?;
    let mut joints = animator.joint_pose();
    let sample = |progress, pose| PoseCue::Articulated {
        name: "walk".into(),
        progress,
        joints: pose,
    };
    let first = sample(0.5, joints.clone());
    assert!(animator.update_cued(0.0, &first));
    let revision = animator.revision();
    assert!(!animator.update_cued(0.1, &first));
    assert_eq!(animator.revision(), revision);

    animator.restart_cue();
    assert!(animator.update_cued(0.0, &first));
    let _moved = animator.update(
        0.0,
        LocomotionSnapshot {
            state: LocomotionState::Idle,
            speed: 0.0,
        },
    );
    assert!(!animator.has_pose_cue());
    assert!(animator.update_cued(0.0, &first));
    assert!(animator.has_pose_cue());

    joints.first_mut().ok_or("missing root")?.translation.y = 0.25;
    assert!(animator.update_cued(0.1, &sample(0.5, joints.clone())));
    let shifted = animator.node_global("root").ok_or("missing root")?;
    assert_eq!(shifted.w_axis.y.to_bits(), 0.25_f32.to_bits());
    let next = sample(0.75, joints);
    assert!(animator.update_cued(0.1, &next));
    assert!(animator.sample_fraction("walk", 0.75));
    assert!(animator.update_cued(0.0, &next));
    Ok(())
}

// Regression value: a displayed blend/restored IK pose is not the authored
// clip at the same timestamp. One node and two constant channels cover both
// invalidations and the unchanged-pure fast path; no assets/GPU/map bake.
#[test]
fn modified_authoritative_poses_do_not_masquerade_as_pure_clip_samples() -> Result<(), String> {
    use crate::engine::gltf::{AnimationInterpolation, AnimationPath, PropAnimationChannel};
    let mut model = tiny_rig().model.clone();
    for (index, animation) in model.animations.iter_mut().enumerate() {
        let y = if index == 0 { 1.0 } else { 3.0 };
        animation.channels = vec![PropAnimationChannel {
            node: 0,
            path: AnimationPath::Translation,
            interpolation: AnimationInterpolation::Linear,
            times: vec![0.0, 1.0],
            values: vec![0.0, y, 0.0, 0.0, y, 0.0],
            values_per_key: 3,
        }];
    }
    let mut animator = CharacterAnimator::new(&model).ok_or("missing tiny rig")?;
    let _mixed = animator.sample_blended_fraction("walk", 0.5, "pose_stand", 0.5, 0.25);
    let blend_y = animator.node_global("root").ok_or("root missing")?.w_axis.y;
    let resampled_blend = animator.sample_fraction("walk", 0.5);
    let pure_after_blend = animator.node_global("root").ok_or("root missing")?.w_axis.y;
    let mut adjusted = animator.joint_pose();
    adjusted
        .first_mut()
        .ok_or("root joint missing")?
        .translation
        .y = 0.25;
    assert!(animator.restore_physical_pose("walk", 0.5, &adjusted));
    let resampled_restored = animator.sample_fraction("walk", 0.5);
    let pure_after_restore = animator.node_global("root").ok_or("root missing")?.w_axis.y;
    assert_eq!(blend_y.to_bits(), 1.5_f32.to_bits());
    assert!(
        resampled_blend && pure_after_blend.to_bits() == 3.0_f32.to_bits(),
        "Blend falsely reused as authored clip: y={pure_after_blend}"
    );
    assert!(
        resampled_restored && pure_after_restore.to_bits() == 3.0_f32.to_bits(),
        "Restored physical pose falsely reused as authored clip: y={pure_after_restore}"
    );
    let revision = animator.revision();
    assert!(!animator.sample_fraction("walk", 0.5));
    assert_eq!(animator.revision(), revision);
    assert!(animator.cue.as_ref().is_some_and(|cue| cue.paused));
    Ok(())
}
