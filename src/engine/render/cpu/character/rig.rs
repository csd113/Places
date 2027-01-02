//! Retained node hierarchy, bind transforms and joint classification for pose evaluation.

use crate::engine::entities::balloon::STRING_NODE_NAMES;
use crate::engine::gltf::{PropNode, PropSkin};
use crate::engine::spatial::Aabb;
use glam::{Mat4, Quat, Vec3};

/// One node's local pose: the animator's working TRS.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LocalTrs {
    pub(super) translation: Vec3,
    pub(super) rotation: Quat,
    pub(super) scale: Vec3,
}

impl LocalTrs {
    pub(super) fn from_node(node: &PropNode) -> Self {
        Self {
            translation: Vec3::from(node.translation),
            rotation: Quat::from_xyzw(
                node.rotation[0],
                node.rotation[1],
                node.rotation[2],
                node.rotation[3],
            ),
            scale: Vec3::from(node.scale),
        }
    }

    /// Interpolates between two local poses; rotations take the short arc.
    pub(super) fn blend(self, other: Self, t: f32) -> Self {
        Self {
            translation: self.translation.lerp(other.translation, t),
            rotation: self.rotation.slerp(other.rotation, t),
            scale: self.scale.lerp(other.scale, t),
        }
    }

    pub(super) fn matrix(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }
}

/// How one node participates in the procedural locomotion driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JointKind {
    Other,
    Body,
    Spine,
    Chest,
    Neck,
    Head,
    LegUpper,
    LegLower,
    LegPaw,
    Tail,
}

/// One node's procedural pose data, precomputed at spawn.
#[derive(Clone, Copy, Debug)]
pub(super) struct NodePose {
    pub(super) kind: JointKind,
    /// Diagonal gait pair: front-left with rear-right.
    pub(super) pair: u8,
    /// True for a front leg, a front-chain node or the head; false otherwise.
    pub(super) front: bool,
    /// Tail segment number (`1` at the base) or leg index, for phase offsets.
    pub(super) index: u8,
    /// Whether this node carries the walking bob (a body-chain node).
    pub(super) body: bool,
    /// The character's lateral (right) axis expressed in the node's parent
    /// space; a rotation about it swings the limb forward and back.
    pub(super) axis_lateral: Vec3,
    /// The character's up axis expressed in the node's parent space; a
    /// rotation about it swings the tail or body sideways.
    pub(super) axis_up: Vec3,
    /// Parent-space direction of the character's up axis, for body bob.
    pub(super) up_in_parent: Vec3,
}

/// The retained skeleton, in the form the per-frame pose evaluation needs.
pub(super) struct Rig {
    pub(super) nodes: Vec<PropNode>,
    /// Parents before children, so one forward pass composes every global.
    pub(super) order: Vec<u16>,
    /// Each node's contiguous interval in depth-first parent-before-child order.
    pub(super) subtrees: Vec<std::ops::Range<usize>>,
    pub(super) parent: Vec<Option<u16>>,
    /// Node global transform in the rest pose.
    pub(super) rest_global: Vec<Mat4>,
    /// Per joint slot: the joint node's rest global inverse.
    pub(super) joint_rest_inverse: Vec<Mat4>,
    /// Per joint slot: the joint's node index.
    pub(super) joint_nodes: Vec<u16>,
    /// The node carrying the skinned mesh, when the asset names one.
    pub(super) mesh_node: Option<u16>,
    /// Per-node procedural classification and axes.
    pub(super) pose: Vec<NodePose>,
}

impl Rig {
    /// Builds the retained rig from one model's skin.
    pub(super) fn new(skin: &PropSkin) -> Option<Self> {
        Self::assemble(
            skin.nodes.clone(),
            skin.joints.clone(),
            skin.root,
            skin.mesh_node,
        )
    }

    /// Builds a rig for a rigid animated model (clips, no skin): every node is
    /// its own one-joint chain, so a vertex bound to node `i` follows that
    /// node's animated global transform.
    pub(super) fn new_rigid(nodes: &[PropNode]) -> Option<Self> {
        if nodes.is_empty() {
            return None;
        }
        let joints: Vec<u16> = (0..nodes.len())
            .filter_map(|index| u16::try_from(index).ok())
            .collect();
        if joints.len() != nodes.len() {
            return None;
        }
        let root = nodes
            .iter()
            .position(|node| node.parent.is_none())
            .and_then(|index| u16::try_from(index).ok());
        Self::assemble(nodes.to_vec(), joints, root, None)
    }

    /// Shared rig construction for a skin or a rigid node hierarchy.
    fn assemble(
        nodes: Vec<PropNode>,
        joints: Vec<u16>,
        root: Option<u16>,
        mesh_node: Option<u16>,
    ) -> Option<Self> {
        let node_count = nodes.len();
        if node_count == 0 {
            return None;
        }
        let parent: Vec<Option<u16>> = nodes.iter().map(|node| node.parent).collect();
        let (order, subtrees) = subtree_order(&parent)?;
        let mut rest_global: Vec<Mat4> = vec![Mat4::IDENTITY; node_count];
        for node in &order {
            let index = usize::from(*node);
            let local = nodes.get(index).map(PropNode::local_transform)?;
            let global = parent
                .get(index)
                .copied()
                .flatten()
                .map_or(local, |parent_index| {
                    rest_global
                        .get(usize::from(parent_index))
                        .copied()
                        .unwrap_or(Mat4::IDENTITY)
                        .mul_mat4(&local)
                });
            if let Some(slot) = rest_global.get_mut(index) {
                *slot = global;
            }
        }
        let mut joint_rest_inverse: Vec<Mat4> = Vec::with_capacity(joints.len());
        for joint in &joints {
            let global = rest_global.get(usize::from(*joint)).copied()?;
            let determinant = global.determinant();
            let inverse = if determinant.is_finite() && determinant.abs() > 1.0e-12 {
                global.inverse()
            } else {
                Mat4::IDENTITY
            };
            joint_rest_inverse.push(inverse);
        }
        let mut pose: Vec<NodePose> = Vec::with_capacity(node_count);
        for (index, node) in nodes.iter().enumerate() {
            let parent_rotation =
                parent
                    .get(index)
                    .copied()
                    .flatten()
                    .map_or(Quat::IDENTITY, |parent_index| {
                        rest_global
                            .get(usize::from(parent_index))
                            .copied()
                            .map_or(Quat::IDENTITY, rest_rotation)
                    });
            let kind = classify_joint(&node.name);
            let mut node_pose = NodePose {
                kind,
                pair: 0,
                front: matches!(
                    kind,
                    JointKind::LegUpper | JointKind::LegLower | JointKind::LegPaw
                ),
                index: 0,
                body: kind == JointKind::Body,
                axis_lateral: parent_rotation.inverse().mul_vec3(Vec3::X),
                axis_up: parent_rotation.inverse().mul_vec3(Vec3::Y),
                up_in_parent: parent_rotation.inverse().mul_vec3(Vec3::Y),
            };
            if let Some((pair, front, leg_index)) = leg_facts(&node.name) {
                node_pose.pair = pair;
                node_pose.front = front;
                node_pose.index = leg_index;
            } else if kind == JointKind::Tail {
                node_pose.index = tail_index(&node.name);
            }
            pose.push(node_pose);
        }
        // A rig with no node named like a body still gets a bob carrier: the
        // rig's root, whose parent is by definition the outermost node, so the
        // character's up axis is its parent-space Y.
        if !pose.iter().any(|node| node.body)
            && let Some(leg_root) = root
            && let Some(slot) = pose.get_mut(usize::from(leg_root))
        {
            slot.body = true;
            slot.up_in_parent = Vec3::Y;
        }
        Some(Self {
            nodes,
            order,
            subtrees,
            parent,
            rest_global,
            joint_rest_inverse,
            joint_nodes: joints,
            mesh_node,
            pose,
        })
    }
}

/// Rotation part of a global matrix, for expressing world axes in parent
/// space.
fn rest_rotation(global: Mat4) -> Quat {
    let (_, rotation, _) = global.to_scale_rotation_translation();
    if rotation.is_finite() {
        rotation.normalize()
    } else {
        Quat::IDENTITY
    }
}

/// Traverse the parent relation used for composition. An invalid parent or
/// unreachable cycle fails construction. Use an explicit stack for deep rigs.
fn subtree_order(parent: &[Option<u16>]) -> Option<(Vec<u16>, Vec<std::ops::Range<usize>>)> {
    let mut children = vec![Vec::new(); parent.len()];
    let mut stack = Vec::new();
    for (index, parent_node) in parent.iter().enumerate().rev() {
        let node = u16::try_from(index).ok()?;
        if let Some(owner) = parent_node {
            children.get_mut(usize::from(*owner))?.push(node);
        } else {
            stack.push((node, false));
        }
    }
    let mut order = Vec::with_capacity(parent.len());
    let mut subtrees = vec![0..0; parent.len()];
    while let Some((node, exiting)) = stack.pop() {
        let index = usize::from(node);
        let span = subtrees.get_mut(index)?;
        if exiting {
            span.end = order.len();
        } else {
            span.start = order.len();
            order.push(node);
            stack.push((node, true));
            stack.extend(children.get(index)?.iter().map(|&child| (child, false)));
        }
    }
    (order.len() == parent.len()).then_some((order, subtrees))
}

/// Classifies a joint by its name, case-insensitively.
fn classify_joint(name: &str) -> JointKind {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("leg_") {
        if lower.ends_with("_upper") {
            return JointKind::LegUpper;
        }
        if lower.ends_with("_lower") {
            return JointKind::LegLower;
        }
        if lower.ends_with("_paw") {
            return JointKind::LegPaw;
        }
    }
    if lower.starts_with("tail_") {
        return JointKind::Tail;
    }
    match lower.as_str() {
        "root" | "pelvis" | "hips" | "hip" | "body" => JointKind::Body,
        "spine" => JointKind::Spine,
        "chest" => JointKind::Chest,
        "neck" => JointKind::Neck,
        "head" => JointKind::Head,
        _ => JointKind::Other,
    }
}

/// Diagonal pair, front/rear flag and joint index of a leg node, or `None`.
fn leg_facts(name: &str) -> Option<(u8, bool, u8)> {
    let lower = name.to_ascii_lowercase();
    let side = ["_upper", "_lower", "_paw"].iter().find_map(|suffix| {
        lower
            .strip_prefix("leg_")
            .and_then(|rest| rest.strip_suffix(suffix))
    })?;
    let mut characters = side.chars();
    let front = matches!(characters.next(), Some('f'));
    let left = matches!(characters.next(), Some('l'));
    let pair = u8::from(front != left);
    let index = u8::from(!front);
    Some((pair, front, index))
}

/// Numeric tail segment, `1` when the name has no number.
fn tail_index(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    lower
        .strip_prefix("tail_")
        .and_then(|rest| rest.parse::<u8>().ok())
        .unwrap_or(1)
}

#[derive(Clone, Copy)]
pub(super) struct BalloonRig {
    pub(super) body: usize,
    pub(super) strings: [usize; 12],
    pub(super) body_bounds: Aabb,
}

impl BalloonRig {
    pub(super) fn new(model: &crate::engine::gltf::PropModel, rig: &Rig) -> Option<Self> {
        if model.skin.is_some() {
            return None;
        }
        let body = rig
            .nodes
            .iter()
            .position(|node| node.name == "balloon_body")?;
        let parent = rig.nodes.get(body)?.parent;
        let parent_global = parent
            .and_then(|index| rig.rest_global.get(usize::from(index)))
            .copied()
            .unwrap_or(Mat4::IDENTITY);
        if parent_global
            .to_cols_array()
            .iter()
            .zip(Mat4::IDENTITY.to_cols_array())
            .any(|(actual, expected)| (*actual - expected).abs() > 0.00001)
        {
            return None;
        }
        let mut strings = [0_usize; 12];
        for (slot, name) in strings.iter_mut().zip(STRING_NODE_NAMES) {
            let index = rig.nodes.iter().position(|node| node.name == name)?;
            if rig.nodes.get(index)?.parent != parent {
                return None;
            }
            *slot = index;
        }
        let inverse = rig.rest_global.get(body)?.inverse();
        let mut body_bounds = Aabb::EMPTY;
        for (index, vertex) in model.vertices.iter().enumerate() {
            if model
                .joints
                .get(index)
                .and_then(|joints| joints.first())
                .and_then(|joint| rig.joint_nodes.get(usize::from(*joint)))
                .is_some_and(|node| usize::from(*node) == body)
            {
                body_bounds.expand(
                    inverse
                        .transform_point3(Vec3::from_array(vertex.pos))
                        .to_array(),
                );
            }
        }
        (!body_bounds.is_empty()).then_some(Self {
            body,
            strings,
            body_bounds,
        })
    }
}
