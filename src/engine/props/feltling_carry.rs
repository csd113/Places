//! Supplemental carry motions for the reviewed Feltling, with no replacement rig.
use crate::engine::gltf::{PropModel, parse_glb};

pub const BASE_MODEL: &str = "entities/feltling/model/feltling.glb";
pub const CLIP_MODEL: &str = "entities/feltling/model/feltling_carry.glb";
pub const NEUTRAL_IDLE: &str = "idle_relaxed";
pub const NEUTRAL_STAND: &str = "pose_stand";
const TABLETOP_CLIPS: &[&str] = &[
    "carry_idle",
    "carry_walk",
    "pick_up_tabletop",
    "set_down_tabletop",
];
const FLOOR_CLIPS: &[&str] = &["pick_up_floor", "set_down_floor"];

pub fn is_feltling(model: &str) -> bool {
    model == BASE_MODEL || model == super::feltling_costume::FELTLING_ID
}

pub(super) fn ensure_neutral_stand(model: &mut PropModel) {
    if model
        .animations
        .iter()
        .any(|clip| clip.name == NEUTRAL_IDLE || clip.name == NEUTRAL_STAND)
    {
        return;
    }
    model.animations.push(crate::engine::gltf::PropAnimation {
        name: NEUTRAL_STAND.to_owned(),
        duration: 0.0,
        channels: Vec::new(),
        looped: false,
        reference_speed_mps: None,
        kind: None,
    });
}

pub(super) fn append(base: &mut PropModel, bytes: &[u8]) -> Result<(), String> {
    let mut supplemental = parse_glb(bytes).map_err(|error| error.to_string())?;
    if supplemental.nodes != base.nodes {
        return Err("Feltling carry clip target hierarchy differs from the approved rig".into());
    }
    // Older installs shipped only the tabletop and walking clips. A floor
    // supplement must provide both transitions when either is present.
    let floor_clips = if supplemental
        .animations
        .iter()
        .any(|clip| FLOOR_CLIPS.contains(&clip.name.as_str()))
    {
        FLOOR_CLIPS
    } else {
        &[]
    };
    let names = || TABLETOP_CLIPS.iter().chain(floor_clips);
    supplemental
        .animations
        .retain(|clip| names().any(|name| *name == clip.name));
    if supplemental.animations.len() != names().count()
        || !names().all(|name| {
            supplemental
                .animations
                .iter()
                .filter(|clip| {
                    clip.name == *name && clip.duration > 0.0 && !clip.channels.is_empty()
                })
                .count()
                == 1
                && !base.animations.iter().any(|clip| clip.name == *name)
        })
    {
        return Err("Feltling carry clips are missing, empty, or duplicated".into());
    }
    for clip in &mut supplemental.animations {
        clip.looped = clip.name.starts_with("carry_");
    }
    base.animations.extend(supplemental.animations);
    Ok(())
}
