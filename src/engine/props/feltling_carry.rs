//! Supplemental carry motions for the reviewed Feltling, with no replacement rig.
use crate::engine::gltf::{PropModel, parse_glb};

pub const BASE_MODEL: &str = "entities/feltling/model/feltling.glb";
pub const CLIP_MODEL: &str = "entities/feltling/model/feltling_carry.glb";
const NAMES: [&str; 4] = [
    "carry_idle",
    "carry_walk",
    "pick_up_tabletop",
    "set_down_tabletop",
];

pub fn is_feltling(model: &str) -> bool {
    model == BASE_MODEL || model == super::feltling_costume::FELTLING_ID
}

pub(super) fn append(base: &mut PropModel, bytes: &[u8]) -> Result<(), String> {
    let mut supplemental = parse_glb(bytes).map_err(|error| error.to_string())?;
    if supplemental.nodes != base.nodes {
        return Err("Feltling carry clip target hierarchy differs from the approved rig".into());
    }
    supplemental
        .animations
        .retain(|clip| NAMES.contains(&clip.name.as_str()));
    if supplemental.animations.len() != NAMES.len()
        || !NAMES.iter().all(|name| {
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
