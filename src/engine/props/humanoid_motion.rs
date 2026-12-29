//! Explicit clip supplements for the reviewed humanoid rigs.
use crate::engine::gltf::{
    AnimationPath, PropAnimation, PropModel, PropNode, parse_animation_supplement,
};

const MANNEQUIN: &str = "entities/mannequin/model/mannequin.glb";
const MANNEQUIN_WAVE: &str = "entities/mannequin/model/mannequin_wave_motion.glb";
const MANNEQUIN_HANDS: &str = "entities/mannequin/model/mannequin_hand_motion.glb";
pub const FINGER_CLIPS: [&str; 15] = [
    "hc_cup",
    "hc_lift",
    "hc_rest",
    "hc_handle",
    "hc_trigger",
    "hc_press",
    "hc_brace",
    "hc_round",
    "hc_rail",
    "hc_offer",
    "hc_toss",
    "hc_wave",
    "hc_point",
    "hc_beckon",
    "hc_pinch",
];
pub const TWO_ARM_WAVE: &str = "Waving_Both_Arms";
const SKELETON: &str = "entities/skeleton/model/skeleton.glb";
const COLLECTION: &str = "entities/skeleton/model/collection_skeleton.glb";
const PUMPKIN: &str = "entities/pumpkin-skeleton/model/pumpkin-skeleton.glb";

#[derive(Clone, Copy)]
enum Group {
    Gestures,
    Travel,
    Interaction,
    Pistol,
    TwoArmWave,
    Hands,
    WindowTraversal,
}

/// Installed player and tool motion can supplement old packages without
/// changing the map's required humanoid files.
pub(super) fn optional_supplements(model_path: &str) -> impl Iterator<Item = Supplement> + use<> {
    (model_path == MANNEQUIN)
        .then_some([
            (crate::engine::rules::pistol::NPC_MOTION, Group::Pistol),
            (MANNEQUIN_WAVE, Group::TwoArmWave),
            (MANNEQUIN_HANDS, Group::Hands),
            (
                crate::engine::level::zombie_horde::CLAMBER_MOTION,
                Group::WindowTraversal,
            ),
        ])
        .into_iter()
        .flatten()
        .map(|(path, group)| Supplement {
            path,
            group,
            model: MANNEQUIN,
        })
}

#[derive(Clone, Copy)]
pub(super) struct Supplement {
    pub(super) path: &'static str,
    group: Group,
    model: &'static str,
}

pub(super) fn supplements(model_path: &str) -> impl Iterator<Item = Supplement> + use<> {
    let (model, paths) = match model_path {
        super::feltling_carry::BASE_MODEL => (
            super::feltling_carry::BASE_MODEL,
            [
                "entities/feltling/model/feltling_default_motion.glb",
                "entities/feltling/model/feltling_travel_motion.glb",
                "entities/feltling/model/feltling_contact_motion.glb",
            ],
        ),
        MANNEQUIN => (
            MANNEQUIN,
            [
                "entities/mannequin/model/mannequin_default_motion.glb",
                "entities/mannequin/model/mannequin_travel_motion.glb",
                "entities/mannequin/model/mannequin_contact_motion.glb",
            ],
        ),
        SKELETON | COLLECTION => (
            if model_path == SKELETON {
                SKELETON
            } else {
                COLLECTION
            },
            [
                "entities/skeleton/model/skeleton_default_motion.glb",
                "entities/skeleton/model/skeleton_travel_motion.glb",
                "entities/skeleton/model/skeleton_contact_motion.glb",
            ],
        ),
        PUMPKIN => (
            PUMPKIN,
            [
                "entities/pumpkin-skeleton/model/pumpkin-skeleton_default_motion.glb",
                "entities/pumpkin-skeleton/model/pumpkin-skeleton_travel_motion.glb",
                "entities/pumpkin-skeleton/model/pumpkin-skeleton_contact_motion.glb",
            ],
        ),
        _ => ("", [""; 3]),
    };
    [Group::Gestures, Group::Travel, Group::Interaction]
        .into_iter()
        .zip(paths)
        .filter(|(_, path)| !path.is_empty())
        .map(move |(group, path)| Supplement { path, group, model })
}

pub fn paths(model: &str) -> impl Iterator<Item = &'static str> + use<> {
    (model == super::feltling_carry::BASE_MODEL)
        .then_some(super::feltling_carry::CLIP_MODEL)
        .into_iter()
        .chain(supplements(model).map(|supplement| supplement.path))
}

pub fn aliases(model: &str) -> &'static [(&'static str, &'static str)] {
    match model {
        super::feltling_carry::BASE_MODEL | "entities/feltling/model/feltling.glb#elf" => &[
            ("point", "Pointing"),
            ("wave", TWO_ARM_WAVE),
            ("turn_to_face_left", "turn_in_place_left"),
            ("turn_to_face_right", "turn_in_place_right"),
        ],
        MANNEQUIN => &[
            ("sit_down_chair", "sit_down"),
            ("carry_idle_two_hands", "carry_idle"),
            ("carry_walk_two_hands", "carry_walk"),
            ("pick_up_floor_generic", "pick_up_floor"),
            ("set_down_floor_generic", "set_down_floor"),
            ("pick_up_surface_generic", "pick_up_tabletop"),
            ("set_down_surface_generic", "set_down_tabletop"),
            ("door_open_generic", "door_open_push"),
            ("door_close_generic", "door_close_pull"),
            // The original mannequin clips use the opposite signed yaw.
            ("turn_to_face_left", "turn_in_place_right"),
            ("turn_to_face_right", "turn_in_place_left"),
        ],
        _ if supplements(model).next().is_some() => &[
            ("turn_to_face_left", "turn_in_place_left"),
            ("turn_to_face_right", "turn_in_place_right"),
        ],
        _ => &[],
    }
}

const GESTURES: &[&str] = &[
    "idle_relaxed",
    "weight_shift",
    "look_around",
    "notice",
    "nod",
    "shake_head",
    "beckon",
    "shrug",
    "talk",
    "listen",
];
const SEAT_VARIATIONS: &[&str] = &["seated_look", "seated_talk", "seated_lean_forward"];
const SEAT_TRANSITIONS: &[&str] = &["sit_down_chair", "seated_idle", "stand_up"];
const TRAVEL: &[&str] = &[
    "jog",
    "start_walk",
    "stop_walk",
    "sidestep_left",
    "sidestep_right",
    "step_back",
    "turn_in_place_left",
    "turn_in_place_right",
    "crouch_down",
    "stand_from_crouch",
    "stairs_up",
    "stairs_down",
    "step_over_low_obstacle",
    "land",
    "regain_balance",
];
const INTERACTIONS: &[&str] = &[
    "carry_idle_one_hand",
    "carry_walk_one_hand",
    "reach_floor",
    "reach_surface",
    "hand_over",
    "drop",
    "throw",
    "press_button",
    "pull_lever",
    "operate_machine",
    "lean_on_counter",
    "stock_shelf",
];
const TWO_HAND_INTERACTIONS: &[&str] = &[
    "carry_idle_two_hands",
    "carry_walk_two_hands",
    "pick_up_floor_generic",
    "set_down_floor_generic",
    "pick_up_surface_generic",
    "set_down_surface_generic",
    "door_open_generic",
    "door_close_generic",
];

impl Supplement {
    fn clip_groups(self) -> [&'static [&'static str]; 5] {
        let feltling = self.model == super::feltling_carry::BASE_MODEL;
        let mannequin = self.model == MANNEQUIN;
        match self.group {
            Group::Gestures => [
                GESTURES,
                if feltling { &[] } else { &["wave", "point"] },
                if feltling || mannequin {
                    &[]
                } else {
                    SEAT_TRANSITIONS
                },
                if feltling || mannequin {
                    &[]
                } else {
                    SEAT_VARIATIONS
                },
                if self.model == SKELETON {
                    &["walk"]
                } else {
                    &[]
                },
            ],
            Group::Travel => [
                TRAVEL,
                if mannequin {
                    &[]
                } else {
                    &["crouch_idle", "crouch_walk"]
                },
                if feltling || mannequin { &[] } else { &["run"] },
                if mannequin { &["jump"] } else { &[] },
                &[],
            ],
            Group::Interaction => [
                INTERACTIONS,
                if mannequin {
                    &[]
                } else {
                    TWO_HAND_INTERACTIONS
                },
                if feltling || mannequin {
                    SEAT_VARIATIONS
                } else {
                    &[]
                },
                if feltling { SEAT_TRANSITIONS } else { &[] },
                &[],
            ],
            Group::Pistol => [&["pistol_idle", "pistol_walk"], &[], &[], &[], &[]],
            Group::WindowTraversal => [
                &[crate::engine::level::zombie_horde::CLAMBER_CLIP],
                &[],
                &[],
                &[],
                &[],
            ],
            Group::TwoArmWave => [&[TWO_ARM_WAVE], &[], &[], &[], &[]],
            Group::Hands => [&FINGER_CLIPS, &[], &[], &[], &[]],
        }
    }

    pub(super) fn append(self, base: &mut PropModel, bytes: &[u8]) -> Result<(), String> {
        let groups = self.clip_groups();
        let mut clips = parse_animation_supplement(bytes, &base.nodes, |name| {
            groups.iter().any(|group| group.contains(&name))
        })
        .map_err(|error| format!("{}: {error}", self.path))?;
        for name in groups.into_iter().flatten() {
            if clips
                .iter()
                .filter(|clip| {
                    clip.name == *name && clip.duration > 0.0 && !clip.channels.is_empty()
                })
                .count()
                != 1
                || base
                    .animations
                    .iter()
                    .any(|clip| clip.name.eq_ignore_ascii_case(name))
            {
                return Err(format!(
                    "{}: missing, empty or duplicate clip {name}",
                    self.path
                ));
            }
        }
        if clips.len() != groups.into_iter().flatten().count() {
            return Err(format!("{}: duplicate supplemental clips", self.path));
        }
        for clip in &mut clips {
            if matches!(self.group, Group::Hands) && !finger_mask(&base.nodes, clip) {
                return Err(format!(
                    "{}: invalid finger mask for {}",
                    self.path, clip.name
                ));
            }
            clip.looped = matches!(
                clip.name.as_str(),
                "idle_relaxed"
                    | "seated_idle"
                    | "walk"
                    | "jog"
                    | "run"
                    | "crouch_idle"
                    | "crouch_walk"
                    | "carry_idle_one_hand"
                    | "carry_walk_one_hand"
                    | "carry_idle_two_hands"
                    | "carry_walk_two_hands"
                    | "pistol_idle"
                    | "pistol_walk"
            );
            if matches!(self.group, Group::Travel) {
                clip.reference_speed_mps = match clip.name.as_str() {
                    "jog" if self.model == MANNEQUIN => Some(1.079_24),
                    "jog" if self.model == super::feltling_carry::BASE_MODEL => Some(0.234_26),
                    "crouch_walk" if self.model == super::feltling_carry::BASE_MODEL => {
                        Some(0.098_93)
                    }
                    "jog" => Some(1.136_67),
                    "run" => Some(1.826_79),
                    "crouch_walk" => Some(0.48),
                    _ => clip.reference_speed_mps,
                };
            }
        }
        base.animations.extend(clips);
        Ok(())
    }
}

/// Exactly one local rotation per named phalanx. Twenty channels alone
/// would also admit duplicates, translations or a misplaced wrist key.
fn finger_mask(nodes: &[PropNode], clip: &PropAnimation) -> bool {
    const FINGERS: [&str; 10] = [
        "index.01",
        "index.02",
        "middle.01",
        "middle.02",
        "ring.01",
        "ring.02",
        "pinky.01",
        "pinky.02",
        "thumb.01",
        "thumb.02",
    ];
    clip.channels.len() == 20
        && [".L", ".R"].into_iter().all(|side| {
            FINGERS.into_iter().all(|finger| {
                clip.channels.iter().any(|channel| {
                    channel.path == AnimationPath::Rotation
                        && nodes
                            .get(usize::from(channel.node))
                            .is_some_and(|node| node.name.strip_suffix(side) == Some(finger))
                })
            })
        })
}
