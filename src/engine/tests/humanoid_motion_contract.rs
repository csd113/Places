//! Guard the shared motion inventory against newly catalogued character rigs.
//! Resolve each distinct eligible model once and sample only the signed turns.

use super::CharacterAnimator;
use crate::engine::{
    assets::{AssetCatalog, AssetType},
    props::{PropAssets, TWO_ARM_WAVE, motion_dependencies, required_humanoid_clips},
};
use glam::Vec3;
use std::{collections::BTreeSet, path::Path};

const NON_HUMANOIDS: &[&str] = &[
    "entities/beach_crab/model/beach_crab.glb",
    "entities/beach_fish/model/beach_fish.glb",
    "entities/beach_seagull/model/beach_seagull.glb",
    "entities/carved-pumpkin/model/carved-pumpkin.glb",
    "entities/cockroach/model/cockroach.glb",
    "entities/rat/model/rat.glb",
    "entities/sheet-ghost/model/sheet-ghost.glb",
    "entities/sheet-ghost-cat/model/sheet-ghost-cat.glb",
    "entities/spooner-man/model/spooner-man.glb",
    "entities/tall_guest/model/tall_guest.glb",
    "environments/arcade/party/models/party_balloon.glb",
    "environments/arcade/party/models/party_cake_lit.glb",
];

#[test]
fn catalogued_humanoids_use_the_shared_motion_contract() -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let catalog = AssetCatalog::load_from_path(&root.join("catalog.json"))
        .ok_or("the maintained character catalog must load")?;
    let mut assets = PropAssets::with_root(root);
    let mut seen = BTreeSet::new();
    for entry in catalog.entries() {
        if entry.asset_type.as_str() != AssetType::ENTITY {
            continue;
        }
        let path = entry
            .model
            .as_deref()
            .ok_or_else(|| format!("character {} has no model", entry.id))?;
        if NON_HUMANOIDS.contains(&path) || !seen.insert(path) {
            continue;
        }
        let asset = assets.resolve(path)?;
        if path == "entities/santa_claus/model/santa_claus.glb"
            && motion_dependencies(path).next().is_none()
        {
            assert_eq!(
                asset.model.skin.as_ref().map(|skin| skin.joints.len()),
                Some(7),
                "the compatibility case is limited to Santa's original unarticulated export"
            );
            assert!(
                ["idle", "walk", "wave"].iter().all(|name| asset
                    .model
                    .animations
                    .iter()
                    .any(|clip| clip.name == *name)),
                "the old Santa retains his three authored clips"
            );
            continue;
        }
        assert!(
            motion_dependencies(path).next().is_some(),
            "{path} needs a shared humanoid motion profile or an explicit non-humanoid exclusion"
        );
        let mut animator = CharacterAnimator::new_shared(&asset)
            .ok_or_else(|| format!("{path} has no character animator"))?;
        for clip in required_humanoid_clips() {
            assert!(
                animator.clip_duration(clip).is_some(),
                "{path} cannot play required clip {clip}"
            );
        }
        assert_turn(&mut animator, path, "turn_to_face_left", true)?;
        assert_turn(&mut animator, path, "turn_to_face_right", false)?;
        if path == "entities/mannequin/model/mannequin.glb" {
            assert_mannequin_wave(&mut animator)?;
        }
    }
    assert!(
        seen.contains("entities/feltling/model/feltling.glb"),
        "exercise the maintained catalog rather than an empty fallback"
    );
    Ok(())
}

// The older shared mannequin wave moves one arm. Sampling the player rig three
// times during its existing catalog load distinguishes the two-arm motion.
fn assert_mannequin_wave(animator: &mut CharacterAnimator) -> Result<(), String> {
    for (fraction, hands_raised) in [(0.0, false), (0.5, true), (1.0, false)] {
        assert!(
            animator.sample_fraction(TWO_ARM_WAVE, fraction),
            "the player's authored wave must be available"
        );
        for (hand, shoulder) in [("hand.L", "upper_arm.L"), ("hand.R", "upper_arm.R")] {
            let height = |joint| {
                animator
                    .node_global(joint)
                    .map(|pose| pose.w_axis.y)
                    .ok_or("wave joint is missing")
            };
            assert_eq!(
                height(hand)? > height(shoulder)?,
                hands_raised,
                "{hand} should lift and return during the wave"
            );
        }
    }
    Ok(())
}

fn assert_turn(
    animator: &mut CharacterAnimator,
    path: &str,
    name: &str,
    positive_yaw: bool,
) -> Result<(), String> {
    let mut facing = |fraction| {
        assert!(
            animator.sample_fraction(name, fraction),
            "{path} could not sample {name} at {fraction}"
        );
        animator
            .node_global("root")
            .map(|root| root.transform_vector3(Vec3::Z).normalize_or_zero())
            .ok_or_else(|| format!("{path} has no pivot root"))
    };
    let start = facing(0.0)?;
    let end = facing(1.0)?;
    let yaw = start.cross(end).y;
    assert!(
        yaw.abs() > 0.98 && yaw.is_sign_positive() == positive_yaw,
        "{path} {name} must complete its signed quarter turn, got {yaw}"
    );
    Ok(())
}
