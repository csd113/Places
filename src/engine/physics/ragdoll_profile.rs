//! Reviewed physical bones and local collision envelopes for character models.
use glam::{Mat4, Quat, Vec3};
use rapier3d::prelude::{ColliderBuilder, Vector};
use std::ops::Mul;

use super::super::collision::{scaled, subtract, vector};
use crate::engine::gltf::{PropModel, PropSkin};
use crate::engine::props::LoadedPropAsset;
use crate::engine::spatial::Aabb;

pub(super) struct Profile {
    pub segments: Vec<Segment>,
    pub order: Vec<usize>,
    pub parents: Vec<Option<usize>>,
    pub contact_scale: f32,
    pub mannequin: bool,
}

pub(super) struct Segment {
    pub node: usize,
    pub parent: Option<usize>,
    shape: Shape,
    mass: f32,
    pub limits: [[f32; 2]; 3],
    pub rest_rotation: Quat,
}

impl Profile {
    pub(super) fn collider(
        &self,
        segment: &Segment,
        bone_scale: Vec3,
        scale: f32,
    ) -> ColliderBuilder {
        let mass = segment.mass * scale.powi(3);
        if self.mannequin {
            return segment.shape.collider(Vec3::splat(scale)).mass(mass);
        }
        let collider = segment.shape.collider(bone_scale);
        // Thin fitted parts can spin from tiny contact corrections. Bound the
        // radius of gyration to 4% of the rig span without enlarging the shape.
        let mut props = collider.shape.mass_properties(1.0);
        props.set_mass(mass, true);
        let min_inertia = mass * (self.contact_scale * scale * 0.04).powi(2);
        props.inv_principal_inertia = props
            .inv_principal_inertia
            .min(Vector::splat(min_inertia.recip()));
        collider.mass_properties(props)
    }
}

enum Shape {
    Box { half: Vec3, center: Vec3 },
    Capsule { half: Vec3, center: Vec3 },
    MannequinCapsule { radius: f32, length: f32 },
}

impl Shape {
    fn collider(&self, scale: Vec3) -> ColliderBuilder {
        match *self {
            Self::Box { half, center } => {
                let dimensions = half.mul(scale);
                ColliderBuilder::cuboid(dimensions.x, dimensions.y, dimensions.z)
                    .translation(vector(center.mul(scale)))
            }
            Self::Capsule {
                half: local_half,
                center,
            } => {
                let half = local_half.mul(scale);
                let (axis, height, width, depth) = if half.x >= half.y && half.x >= half.z {
                    (Vec3::X, half.x, half.y, half.z)
                } else if half.y >= half.z {
                    (Vec3::Y, half.y, half.x, half.z)
                } else {
                    (Vec3::Z, half.z, half.x, half.y)
                };
                let radius = (width * depth).sqrt().min(height);
                let extent = scaled(axis, (height - radius).max(0.000_1));
                ColliderBuilder::capsule_from_endpoints(
                    vector(scaled(extent, -1.0)),
                    vector(extent),
                    radius,
                )
                .translation(vector(center.mul(scale)))
            }
            Self::MannequinCapsule {
                radius: local_radius,
                length: local_length,
            } => {
                let radius = local_radius * scale.x;
                let length = local_length * scale.x;
                ColliderBuilder::capsule_y(length.mul_add(0.5, -radius).max(0.005), radius)
                    .translation(vector(scaled(Vec3::Y, length * 0.5)))
            }
        }
    }
}

type SegmentSpec = (&'static str, Option<&'static str>, f32, f32, f32, [f32; 3]);
const MANNEQUIN: [SegmentSpec; 15] = [
    ("pelvis", None, 0.12, 0.20, 10.0, [0.4, 0.3, 0.3]),
    (
        "spine",
        Some("pelvis"),
        0.13,
        0.42,
        22.0,
        [0.65, 0.45, 0.45],
    ),
    ("neck", Some("spine"), 0.095, 0.34, 5.0, [0.7, 0.8, 0.65]),
    (
        "upper_arm.L",
        Some("spine"),
        0.052,
        0.264,
        2.5,
        [2.5, 1.3, 2.5],
    ),
    (
        "forearm.L",
        Some("upper_arm.L"),
        0.044,
        0.239,
        1.5,
        [2.5, 0.18, 0.18],
    ),
    (
        "hand.L",
        Some("forearm.L"),
        0.035,
        0.15,
        0.5,
        [0.8, 0.45, 0.5],
    ),
    (
        "upper_arm.R",
        Some("spine"),
        0.052,
        0.264,
        2.5,
        [2.5, 1.3, 2.5],
    ),
    (
        "forearm.R",
        Some("upper_arm.R"),
        0.044,
        0.239,
        1.5,
        [2.5, 0.18, 0.18],
    ),
    (
        "hand.R",
        Some("forearm.R"),
        0.035,
        0.15,
        0.5,
        [0.8, 0.45, 0.5],
    ),
    (
        "thigh.L",
        Some("pelvis"),
        0.070,
        0.385,
        7.0,
        [1.6, 0.6, 0.8],
    ),
    (
        "shin.L",
        Some("thigh.L"),
        0.055,
        0.398,
        3.0,
        [2.4, 0.08, 0.08],
    ),
    (
        "foot.L",
        Some("shin.L"),
        0.045,
        0.18,
        1.0,
        [0.65, 0.25, 0.3],
    ),
    (
        "thigh.R",
        Some("pelvis"),
        0.070,
        0.385,
        7.0,
        [1.6, 0.6, 0.8],
    ),
    (
        "shin.R",
        Some("thigh.R"),
        0.055,
        0.398,
        3.0,
        [2.4, 0.08, 0.08],
    ),
    (
        "foot.R",
        Some("shin.R"),
        0.045,
        0.18,
        1.0,
        [0.65, 0.25, 0.3],
    ),
];

struct Bone {
    name: &'static str,
    parent: Option<&'static str>,
    limits: [f32; 3],
    capsule: bool,
}

const CORE: [f32; 3] = [0.48, 0.37, 0.48];
const NECK: [f32; 3] = [0.65, 0.85, 0.55];
const SHOULDER: [f32; 3] = [1.8, 0.9, 1.5];
const KNEE: [f32; 3] = [1.65, 0.15, 0.22];
const FOOT: [f32; 3] = [0.75, 0.35, 0.4];
const TAIL: [f32; 3] = [0.7, 0.32, 0.68];

const fn root(name: &'static str) -> Bone {
    Bone {
        name,
        parent: None,
        limits: CORE,
        capsule: false,
    }
}

const fn bone(name: &'static str, parent: &'static str, limits: [f32; 3]) -> Bone {
    Bone {
        name,
        parent: Some(parent),
        limits,
        capsule: true,
    }
}

const fn trunk(name: &'static str, parent: &'static str, limits: [f32; 3]) -> Bone {
    Bone {
        capsule: false,
        ..bone(name, parent, limits)
    }
}

const FELTLING: &[Bone] = &[
    root("pelvis"),
    trunk("spine", "pelvis", CORE),
    bone("head", "spine", NECK),
    bone("upper_arm.L", "spine", SHOULDER),
    bone("forearm.L", "upper_arm.L", KNEE),
    bone("hand.L", "forearm.L", FOOT),
    bone("upper_arm.R", "spine", SHOULDER),
    bone("forearm.R", "upper_arm.R", KNEE),
    bone("hand.R", "forearm.R", FOOT),
    bone("thigh.L", "pelvis", SHOULDER),
    bone("shin.L", "thigh.L", KNEE),
    bone("foot.L", "shin.L", FOOT),
    bone("thigh.R", "pelvis", SHOULDER),
    bone("shin.R", "thigh.R", KNEE),
    bone("foot.R", "shin.R", FOOT),
];

const SKELETON: &[Bone] = &[
    root("pelvis"),
    trunk("spine_01", "pelvis", CORE),
    trunk("chest", "spine_01", CORE),
    bone("head", "chest", NECK),
    bone("upperarm_l", "chest", SHOULDER),
    bone("forearm_l", "upperarm_l", KNEE),
    bone("hand_l", "forearm_l", FOOT),
    bone("upperarm_r", "chest", SHOULDER),
    bone("forearm_r", "upperarm_r", KNEE),
    bone("hand_r", "forearm_r", FOOT),
    bone("thigh_l", "pelvis", SHOULDER),
    bone("shin_l", "thigh_l", KNEE),
    bone("foot_l", "shin_l", FOOT),
    bone("thigh_r", "pelvis", SHOULDER),
    bone("shin_r", "thigh_r", KNEE),
    bone("foot_r", "shin_r", FOOT),
];

const QUADRUPED: &[Bone] = &[
    root("pelvis"),
    trunk("spine", "pelvis", CORE),
    trunk("chest", "spine", CORE),
    bone("head", "chest", NECK),
    bone("leg_fl_upper", "chest", SHOULDER),
    bone("leg_fl_lower", "leg_fl_upper", KNEE),
    bone("leg_fr_upper", "chest", SHOULDER),
    bone("leg_fr_lower", "leg_fr_upper", KNEE),
    bone("leg_rl_upper", "pelvis", SHOULDER),
    bone("leg_rl_lower", "leg_rl_upper", KNEE),
    bone("leg_rr_upper", "pelvis", SHOULDER),
    bone("leg_rr_lower", "leg_rr_upper", KNEE),
    bone("tail_01", "pelvis", TAIL),
    bone("tail_02", "tail_01", TAIL),
    bone("tail_04", "tail_02", TAIL),
];

// Rat shins and tail tips are too small to support a second chain of
// ground contacts reliably. They retain their captured offsets on each limb.
const RAT: &[Bone] = &[
    root("pelvis"),
    trunk("chest", "pelvis", CORE),
    bone("head", "chest", NECK),
    bone("leg_fl_upper", "chest", SHOULDER),
    bone("leg_fr_upper", "chest", SHOULDER),
    bone("leg_rl_upper", "pelvis", SHOULDER),
    bone("leg_rr_upper", "pelvis", SHOULDER),
    bone("tail_01", "pelvis", [0.65, 0.8, 0.16]),
];

// The lower spine and all three hips share a pivot. The pelvis collider
// carries the lower spine instead of stacking a second free body at that pivot.
const GUEST: &[Bone] = &[
    root("pelvis"),
    bone("spine_mid", "pelvis", CORE),
    bone("spine_chest", "spine_mid", CORE),
    bone("head", "spine_chest", NECK),
    bone("arm_L", "spine_chest", SHOULDER),
    bone("forearm_L", "arm_L", KNEE),
    bone("arm_R", "spine_chest", SHOULDER),
    bone("forearm_R", "arm_R", KNEE),
    bone("leg_front_upper", "pelvis", SHOULDER),
    bone("leg_front_lower", "leg_front_upper", KNEE),
    bone("leg_left_upper", "pelvis", SHOULDER),
    bone("leg_left_lower", "leg_left_upper", KNEE),
    bone("leg_right_upper", "pelvis", SHOULDER),
    bone("leg_right_lower", "leg_right_upper", KNEE),
];

const GHOST: &[Bone] = &[root("body"), trunk("hem", "body", [0.8, 0.35, 0.8])];

const GHOST_CAT: &[Bone] = &[
    root("body"),
    trunk("hem", "body", [0.65, 0.3, 0.65]),
    bone("tail_base", "body", TAIL),
    bone("tail_tip", "tail_base", TAIL),
];

const PUMPKIN: &[Bone] = &[root("body"), bone("stem", "body", [0.24, 0.12, 0.24])];

const FISH: &[Bone] = &[
    root("body"),
    bone("tail", "body", [0.29, 0.95, 0.2]),
    bone("dorsal", "body", [0.16, 0.22, 0.65]),
    bone("pectoral_l", "body", [0.75, 0.35, 0.48]),
    bone("pectoral_r", "body", [0.75, 0.35, 0.48]),
];

const GULL: &[Bone] = &[
    root("body"),
    bone("neck", "body", NECK),
    bone("head", "neck", NECK),
    bone("tail", "body", [0.7, 0.3, 0.23]),
    bone("wing_l", "body", [0.35, 0.7, 1.65]),
    bone("wing_tip_l", "wing_l", [0.25, 1.6, 0.55]),
    bone("wing_r", "body", [0.35, 0.7, 1.65]),
    bone("wing_tip_r", "wing_r", [0.25, 1.6, 0.55]),
    bone("leg_l", "body", [1.15, 0.32, 0.38]),
    bone("foot_l", "leg_l", FOOT),
    bone("leg_r", "body", [1.15, 0.32, 0.38]),
    bone("foot_r", "leg_r", FOOT),
];

const CRAB_LEG: [f32; 3] = [0.58, 0.47, 0.56];
const CLAW: [f32; 3] = [0.54, 0.92, 0.55];
const CRAB: &[Bone] = &[
    root("body"),
    bone("leg_l_01", "body", CRAB_LEG),
    bone("leg_l_02", "body", CRAB_LEG),
    bone("leg_l_03", "body", CRAB_LEG),
    bone("leg_l_04", "body", CRAB_LEG),
    bone("leg_r_01", "body", CRAB_LEG),
    bone("leg_r_02", "body", CRAB_LEG),
    bone("leg_r_03", "body", CRAB_LEG),
    bone("leg_r_04", "body", CRAB_LEG),
    bone("claw_l", "body", CLAW),
    bone("pincer_l", "claw_l", [0.3, 0.66, 0.28]),
    bone("claw_r", "body", CLAW),
    bone("pincer_r", "claw_r", [0.3, 0.66, 0.28]),
];

const INSECT_KNEE: [f32; 3] = [0.22, 0.55, 1.16];
const ROACH: &[Bone] = &[
    root("body"),
    bone("head", "body", [0.35, 0.42, 0.33]),
    bone("leg_l_01", "body", CRAB_LEG),
    bone("leg_l_01_shin", "leg_l_01", INSECT_KNEE),
    bone("leg_l_02", "body", CRAB_LEG),
    bone("leg_l_02_shin", "leg_l_02", INSECT_KNEE),
    bone("leg_l_03", "body", CRAB_LEG),
    bone("leg_l_03_shin", "leg_l_03", INSECT_KNEE),
    bone("leg_r_01", "body", CRAB_LEG),
    bone("leg_r_01_shin", "leg_r_01", INSECT_KNEE),
    bone("leg_r_02", "body", CRAB_LEG),
    bone("leg_r_02_shin", "leg_r_02", INSECT_KNEE),
    bone("leg_r_03", "body", CRAB_LEG),
    bone("leg_r_03_shin", "leg_r_03", INSECT_KNEE),
];

const SANTA: &[Bone] = &[
    root("body"),
    bone("head", "body", NECK),
    bone("arm.L", "body", SHOULDER),
    bone("arm.R", "body", SHOULDER),
    bone("leg.L", "body", [1.48, 0.4, 0.54]),
    bone("leg.R", "body", [1.48, 0.4, 0.54]),
];

const GUEST_FEET: &[(&str, &str)] = &[
    ("foot_front", "leg_front_lower"),
    ("foot_left", "leg_left_lower"),
    ("foot_right", "leg_right_lower"),
];

struct Fitted {
    bones: &'static [Bone],
    followers: &'static [(&'static str, &'static str)],
    density: f32,
}

enum CharacterProfile {
    Mannequin,
    Fitted(Fitted),
}

fn character_profile(path: &str) -> Option<CharacterProfile> {
    let source = path.split('#').next()?;
    let fitted = match source {
        "entities/mannequin/model/mannequin.glb" => return Some(CharacterProfile::Mannequin),
        "entities/feltling/model/feltling.glb" | "entities/feltling/model/feltling_carry.glb" => {
            Fitted::new(FELTLING, 115.0)
        }
        "entities/skeleton/model/skeleton.glb"
        | "entities/skeleton/model/collection_skeleton.glb"
        | "entities/pumpkin-skeleton/model/pumpkin-skeleton.glb" => Fitted::new(SKELETON, 380.0),
        "entities/spooner-man/model/spooner-man.glb" => Fitted::new(QUADRUPED, 470.0),
        "entities/rat/model/rat.glb" => Fitted::new(RAT, 470.0),
        "entities/tall_guest/model/tall_guest.glb" => Fitted {
            bones: GUEST,
            followers: GUEST_FEET,
            density: 310.0,
        },
        "entities/sheet-ghost/model/sheet-ghost.glb" => Fitted::new(GHOST, 34.0),
        "entities/sheet-ghost-cat/model/sheet-ghost-cat.glb" => Fitted::new(GHOST_CAT, 34.0),
        "entities/carved-pumpkin/model/carved-pumpkin.glb" => Fitted::new(PUMPKIN, 110.0),
        "entities/beach_fish/model/beach_fish.glb" => Fitted::new(FISH, 250.0),
        "entities/beach_seagull/model/beach_seagull.glb" => Fitted::new(GULL, 160.0),
        "entities/beach_crab/model/beach_crab.glb" => Fitted::new(CRAB, 300.0),
        "entities/cockroach/model/cockroach.glb" => Fitted::new(ROACH, 300.0),
        "entities/santa_claus/model/santa_claus.glb" => Fitted::new(SANTA, 340.0),
        _ => return None,
    };
    Some(CharacterProfile::Fitted(fitted))
}

pub fn has_character_profile(path: &str) -> bool {
    character_profile(path).is_some()
}

fn find_joint(skin: &PropSkin, name: &str) -> Result<usize, String> {
    let mut matches = skin
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| node.name == name);
    let (index, _) = matches
        .next()
        .ok_or_else(|| format!("missing ragdoll joint '{name}'"))?;
    if matches.next().is_some() || !skin.joints.iter().any(|joint| usize::from(*joint) == index) {
        return Err(format!(
            "ragdoll joint '{name}' must be unique and skin-bound"
        ));
    }
    Ok(index)
}

fn parents_first(skin: &PropSkin) -> Result<Vec<usize>, String> {
    let mut placed = vec![false; skin.nodes.len()];
    let mut order = Vec::with_capacity(skin.nodes.len());
    while order.len() < skin.nodes.len() {
        let before = order.len();
        for (index, node) in skin.nodes.iter().enumerate() {
            if node
                .parent
                .is_none_or(|parent| placed.get(usize::from(parent)).copied().unwrap_or(false))
                && let Some(slot) = placed.get_mut(index)
                && !*slot
            {
                *slot = true;
                order.push(index);
            }
        }
        if order.len() == before {
            return Err("invalid ragdoll skeleton hierarchy".into());
        }
    }
    Ok(order)
}

fn rest_globals(skin: &PropSkin, order: &[usize]) -> Result<Vec<Mat4>, String> {
    let mut rest = vec![Mat4::IDENTITY; skin.nodes.len()];
    for &index in order {
        let node = skin.nodes.get(index).ok_or("missing rest node")?;
        let local = node.local_transform();
        let global = node
            .parent
            .and_then(|parent| rest.get(usize::from(parent)))
            .map_or(local, |parent| parent.mul_mat4(&local));
        if !global.is_finite() || global.determinant() <= 1.0e-8 {
            return Err(format!("invalid rest transform at '{}'", node.name));
        }
        *rest.get_mut(index).ok_or("missing rest transform")? = global;
    }
    Ok(rest)
}

fn relative_rotation(rest: &[Mat4], parent: usize, child: usize) -> Result<Quat, String> {
    let parent_rest = rest.get(parent).ok_or("missing parent rest")?;
    let child_rest = rest.get(child).ok_or("missing child rest")?;
    let (_, rotation, _) = parent_rest
        .inverse()
        .mul_mat4(child_rest)
        .to_scale_rotation_translation();
    Ok(rotation)
}

fn limit_ranges(limits: [f32; 3]) -> [[f32; 2]; 3] {
    limits.map(|angle| [-angle, angle])
}

impl Profile {
    pub(super) fn for_character(asset: &LoadedPropAsset) -> Result<Self, String> {
        let skin = asset
            .model
            .skin
            .as_ref()
            .ok_or("ragdoll requires a skinned model")?;
        match character_profile(&asset.model_path) {
            Some(CharacterProfile::Mannequin) => Self::mannequin(skin),
            Some(CharacterProfile::Fitted(config)) => config.resolve(&asset.model, skin),
            None => Err(format!(
                "no registered ragdoll profile for '{}'",
                asset.model_path
            )),
        }
    }

    pub(super) fn mannequin(skin: &PropSkin) -> Result<Self, String> {
        let order = parents_first(skin)?;
        let rest = rest_globals(skin, &order)?;
        let mut segments: Vec<Segment> = Vec::with_capacity(MANNEQUIN.len());
        for (name, parent_name, radius, length, mass, limits) in MANNEQUIN {
            let node = find_joint(skin, name)?;
            let reference = match name {
                "spine" => 0.1212,
                "neck" => 0.4195,
                "upper_arm.L" | "upper_arm.R" => 0.4192,
                "forearm.L" | "forearm.R" => 0.2636,
                "hand.L" | "hand.R" => 0.2388,
                "thigh.L" | "thigh.R" => 0.0984,
                "shin.L" | "shin.R" => 0.3852,
                "foot.L" | "foot.R" => 0.3981,
                _ => 0.0,
            };
            let mut rest_rotation = Quat::IDENTITY;
            let parent = if let Some(name_of_parent) = parent_name {
                let parent_node = find_joint(skin, name_of_parent)?;
                let node_def = skin
                    .nodes
                    .get(node)
                    .ok_or("missing mannequin profile node")?;
                if node_def.parent.map(usize::from) != Some(parent_node)
                    || (Vec3::from_array(node_def.translation).length() - reference).abs() > 0.015
                {
                    return Err(format!(
                        "unsupported mannequin proportions or hierarchy at '{name}'"
                    ));
                }
                rest_rotation = relative_rotation(&rest, parent_node, node)?;
                Some(
                    segments
                        .iter()
                        .position(|segment| segment.node == parent_node)
                        .ok_or("missing mannequin parent segment")?,
                )
            } else {
                None
            };
            let shape = match name {
                "pelvis" => Shape::Box {
                    half: Vec3::new(0.14, 0.085, 0.09),
                    center: Vec3::new(0.0, 0.075, 0.0),
                },
                "spine" => Shape::Box {
                    half: Vec3::new(0.17, 0.20, 0.10),
                    center: Vec3::new(0.0, 0.23, 0.0),
                },
                _ => Shape::MannequinCapsule { radius, length },
            };
            let mut ranges = limit_ranges(limits);
            if name.starts_with("shin.") {
                ranges[0][0] = -0.1;
            } else if name.starts_with("forearm.") {
                ranges[0][1] = 0.1;
            }
            segments.push(Segment {
                node,
                parent,
                shape,
                mass,
                limits: ranges,
                rest_rotation,
            });
        }
        let parents = skin
            .nodes
            .iter()
            .map(|node| node.parent.map(usize::from))
            .collect();
        let follower_order = order
            .into_iter()
            .filter(|index| !segments.iter().any(|segment| segment.node == *index))
            .collect();
        Ok(Self {
            segments,
            parents,
            order: follower_order,
            contact_scale: 1.0,
            mannequin: true,
        })
    }
}

struct PoseNode {
    parent: Option<usize>,
    owner: Option<usize>,
}

impl Fitted {
    const fn new(bones: &'static [Bone], density: f32) -> Self {
        Self {
            bones,
            density,
            followers: &[],
        }
    }

    fn pose_nodes(
        &self,
        skin: &PropSkin,
        order: &[usize],
        joints: &[usize],
    ) -> Result<Vec<PoseNode>, String> {
        let &root_node = joints.first().ok_or("empty ragdoll profile")?;
        let mut nodes: Vec<_> = skin
            .nodes
            .iter()
            .map(|node| PoseNode {
                parent: node.parent.map(usize::from),
                owner: None,
            })
            .collect();
        for (slot, &node) in joints.iter().enumerate() {
            nodes.get_mut(node).ok_or("invalid physical bone")?.owner = Some(slot);
        }
        for &(follower, source) in self.followers {
            let follower_node = find_joint(skin, follower)?;
            let source_node = find_joint(skin, source)?;
            let owner = nodes
                .get(source_node)
                .and_then(|node| node.owner)
                .ok_or("ragdoll follower needs a physical bone")?;
            *nodes
                .get_mut(follower_node)
                .ok_or("invalid follower bone")? = PoseNode {
                parent: Some(source_node),
                owner: Some(owner),
            };
        }
        for &index in order {
            let node = nodes.get(index).ok_or("invalid pose node")?;
            if node.owner.is_some() {
                continue;
            }
            let owner = node
                .parent
                .and_then(|parent| nodes.get(parent))
                .and_then(|parent| parent.owner);
            let target = nodes.get_mut(index).ok_or("invalid pose node")?;
            target.owner = owner;
            if owner.is_none()
                && u16::try_from(index).is_ok_and(|joint| skin.joints.contains(&joint))
            {
                target.owner = Some(0);
                target.parent = Some(root_node);
            }
        }
        Ok(nodes)
    }

    fn resolve(&self, model: &PropModel, skin: &PropSkin) -> Result<Profile, String> {
        let order = parents_first(skin)?;
        let rest = rest_globals(skin, &order)?;
        let joints = self
            .bones
            .iter()
            .map(|bone| find_joint(skin, bone.name))
            .collect::<Result<Vec<_>, _>>()?;
        let pose = self.pose_nodes(skin, &order, &joints)?;
        let envelopes = fit_colliders(model, skin, &rest, &joints, &pose)?;
        let mut segments: Vec<Segment> = Vec::with_capacity(joints.len());
        for (slot, ((bone, &node), bounds)) in
            self.bones.iter().zip(&joints).zip(envelopes).enumerate()
        {
            let parent = bone
                .parent
                .map(|name| {
                    self.bones
                        .iter()
                        .take(slot)
                        .position(|spec| spec.name == name)
                        .ok_or_else(|| {
                            format!("invalid ragdoll parent '{name}' for '{}'", bone.name)
                        })
                })
                .transpose()?;
            if parent.is_none() != (slot == 0) {
                return Err("ragdoll profile must have one root".into());
            }
            let rest_rotation = if let Some(parent_slot) = parent {
                relative_rotation(
                    &rest,
                    *joints.get(parent_slot).ok_or("missing profile parent")?,
                    node,
                )?
            } else {
                Quat::IDENTITY
            };
            if bounds.is_empty() {
                return Err(format!(
                    "ragdoll joint '{}' has no weighted collision geometry",
                    bone.name
                ));
            }
            let extent = subtract(Vec3::from_array(bounds.max), Vec3::from_array(bounds.min));
            let local_half = scaled(extent, 0.5);
            let center = Vec3::from_array(bounds.centre());
            let minimum = Vec3::splat((local_half.max_element() * 0.09).max(0.000_5));
            // Fitted shapes are an interior contact approximation of the painted mesh.
            let half = scaled(local_half.max(minimum), 0.91);
            let shape = if bone.capsule {
                Shape::Capsule { half, center }
            } else {
                Shape::Box { half, center }
            };
            let mass = 8.0 * half.x * half.y * half.z * self.density;
            segments.push(Segment {
                node,
                parent,
                shape,
                mass,
                limits: limit_ranges(bone.limits),
                rest_rotation,
            });
        }
        let largest_mass = segments
            .iter()
            .map(|part| part.mass)
            .fold(0.0_f32, f32::max);
        for part in &mut segments {
            part.mass = part.mass.max(largest_mass / 48.0);
        }
        let (min, max) = model.bounds().ok_or("ragdoll mesh needs bounds")?;
        let contact_scale = subtract(Vec3::from_array(max), Vec3::from_array(min)).max_element();
        let parents = pose.into_iter().map(|node| node.parent).collect();
        let follower_order = order
            .into_iter()
            .filter(|index| !joints.contains(index))
            .collect();
        Ok(Profile {
            segments,
            order: follower_order,
            parents,
            contact_scale,
            mannequin: false,
        })
    }
}

fn fit_colliders(
    model: &PropModel,
    skin: &PropSkin,
    rest: &[Mat4],
    joints: &[usize],
    pose: &[PoseNode],
) -> Result<Vec<Aabb>, String> {
    let mesh = skin
        .mesh_node
        .and_then(|node| rest.get(usize::from(node)))
        .copied()
        .unwrap_or(Mat4::IDENTITY);
    let frames: Vec<_> = joints
        .iter()
        .map(|&node| {
            rest.get(node)
                .map(|global| global.inverse().mul_mat4(&mesh))
                .ok_or("missing collision frame")
        })
        .collect::<Result<_, _>>()?;
    let mut bounds = vec![Aabb::EMPTY; joints.len()];
    for ((vertex, joint_slots), weights) in
        model.vertices.iter().zip(&model.joints).zip(&model.weights)
    {
        // Dominant skin influence keeps a thin appendage from inflating nearby
        // volumes. Unmodeled tips and controls share their owning segment.
        let owner = joint_slots
            .iter()
            .zip(weights)
            .filter(|(_, weight)| **weight > 0.0)
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .and_then(|(&slot, _)| skin.joints.get(usize::from(slot)))
            .and_then(|&node| pose.get(usize::from(node)))
            .and_then(|node| node.owner);
        if let Some(slot) = owner
            && let (Some(frame), Some(envelope)) = (frames.get(slot), bounds.get_mut(slot))
        {
            let local = frame.transform_point3(Vec3::from_array(vertex.pos));
            envelope.expand(local.to_array());
        }
    }
    Ok(bounds)
}
