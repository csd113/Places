//! Reversible rigid mechanisms sampled from their delivered animation clip.
//! Gameplay publishes exact clip time and oriented boxes from the same rig.

use glam::{Mat4, Vec3};

use super::door::{DoorPhase, DoorStatus};
use super::shutter;
use crate::engine::collision::DoorCollider;
use crate::engine::entity::PoseCue;
use crate::engine::gltf::PropModel;
use crate::engine::level::{AnimatedDoorDef, PropDef};
use crate::engine::render::CharacterAnimator;

/// Resolve only explicitly authored mechanisms; ordinary levels perform no
/// model I/O here. Package dependency validation owns the installed bytes.
/// # Errors
/// Rejects missing assets, clips, nodes or non-upright rigid transforms.
pub fn load(level: &crate::engine::level::LevelDef) -> Result<Vec<AnimatedDoor>, String> {
    if !level.props.iter().any(|prop| prop.animated_door.is_some()) {
        return Ok(Vec::new());
    }
    load_with_assets(
        level,
        &crate::engine::loader::PropCatalog::load_default(),
        &mut crate::engine::props::PropAssets::load_default(),
        &crate::engine::level::LevelSurfaces::new(level),
    )
}

pub(crate) fn load_with_assets(
    level: &crate::engine::level::LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    assets: &mut crate::engine::props::PropAssets,
    surfaces: &crate::engine::level::LevelSurfaces,
) -> Result<Vec<AnimatedDoor>, String> {
    if !level.props.iter().any(|prop| prop.animated_door.is_some()) {
        return Ok(Vec::new());
    }
    let shutter_structure = level
        .props
        .iter()
        .any(|prop| prop.model == shutter::MODEL && prop.animated_door.is_some())
        .then(|| shutter::structure(level));
    let mut doors = Vec::new();
    for (prop, id) in level.props.iter().zip(level.prop_instance_ids()) {
        if prop.animated_door.is_none() {
            continue;
        }
        let path = catalog
            .get(&prop.model)
            .model
            .ok_or_else(|| format!("{id}: missing animated door model"))?;
        let asset = assets.resolve_for_rig_validation(&path)?;
        let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y;
        let mut door = AnimatedDoor::new(id, prop, base_y, &asset.model)?;
        if prop.model == shutter::MODEL
            && let Some(structure) = &shutter_structure
        {
            door.validate_shutter(prop, &asset.model, structure)?;
        }
        doors.push(door);
    }
    Ok(doors)
}

pub struct AnimatedDoor {
    pub id: String,
    def: AnimatedDoorDef,
    animator: CharacterAnimator,
    transform: Mat4,
    duration: f32,
    progress: f32,
    target: f32,
    pub obstructed: bool,
    locked: bool,
    colliders: Vec<DoorCollider>,
    // Largest moving face and whether it pivots, from the rig validation pass.
    moving_leaf: Option<(usize, bool)>,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MotionSnapshot {
    id: String,
    progress: f32,
    target: f32,
    obstructed: bool,
    locked: bool,
}

impl AnimatedDoor {
    pub(crate) fn motion_snapshot(&self) -> MotionSnapshot {
        MotionSnapshot {
            id: self.id.clone(),
            progress: self.progress,
            target: self.target,
            obstructed: self.obstructed,
            locked: self.locked,
        }
    }

    pub(crate) fn accepts_motion(&self, motion: &MotionSnapshot) -> bool {
        motion.id == self.id
            && [motion.progress, motion.target]
                .iter()
                .all(|value| (0.0..=1.0).contains(value))
    }

    pub(crate) fn apply_motion(&mut self, motion: &MotionSnapshot) -> bool {
        let moved = self.progress.to_bits() != motion.progress.to_bits();
        if moved {
            self.progress = motion.progress;
            self.colliders = self.sample(self.progress);
        }
        let changed = moved
            || self.target.to_bits() != motion.target.to_bits()
            || self.obstructed != motion.obstructed
            || self.locked != motion.locked;
        self.target = motion.target;
        self.obstructed = motion.obstructed;
        self.locked = motion.locked;
        changed
    }
    /// Resolve every named box and prove the clip stays upright at bounded
    /// samples. Invalid rigs cannot silently become a visual-only door.
    /// # Errors
    /// Rejects a missing rigid clip, named box or upright rigid transform.
    pub fn new(id: String, prop: &PropDef, base_y: f32, model: &PropModel) -> Result<Self, String> {
        let def = prop.animated_door.clone().ok_or("missing animated door")?;
        if model.skin.is_some() {
            return Err("animated doors require rigid nodes".into());
        }
        let animator = CharacterAnimator::new(model).ok_or("model has no rigid animation")?;
        let duration = animator
            .clip_duration(&def.clip)
            .filter(|value| *value > 0.0)
            .ok_or("animated door clip is missing or has zero duration")?;
        let progress = if def.initial_open { 1.0 } else { 0.0 };
        let mut door = Self {
            id,
            locked: def.locked,
            def,
            animator,
            duration,
            progress,
            target: progress,
            transform: Mat4::from_scale_rotation_translation(
                Vec3::splat(prop.scale),
                glam::Quat::from_rotation_y(prop.rotation_degrees.to_radians()),
                Vec3::new(prop.x, base_y, prop.z),
            ),
            obstructed: false,
            colliders: Vec::new(),
            moving_leaf: None,
        };
        let mut starts = Vec::with_capacity(door.def.boxes.len());
        let mut largest = 0.0;
        for sample in 0_u16..=280 {
            let _changed = door
                .animator
                .sample_fraction(&door.def.clip, f32::from(sample) / 280.0);
            for (index, shape) in door.def.boxes.iter().enumerate() {
                let pose = door
                    .animator
                    .node_global(&shape.node)
                    .ok_or_else(|| format!("missing collider node {}", shape.node))?;
                let up = pose.transform_vector3(Vec3::Y);
                let x = pose.transform_vector3(Vec3::X);
                let z = pose.transform_vector3(Vec3::Z);
                if Vec3::new(up.x, up.y - 1.0, up.z).length() > 1.0e-4
                    || x.y.abs() > 1.0e-4
                    || z.y.abs() > 1.0e-4
                    || (x.length() - 1.0).abs() > 1.0e-4
                    || (z.length() - 1.0).abs() > 1.0e-4
                {
                    return Err("animated door boxes require rigid upright node transforms".into());
                }
                // Stationary jambs and housings often precede the actual leaf.
                if sample == 0 {
                    starts.push((x, pose.w_axis));
                } else if sample == 280
                    && let Some((axis, origin)) = starts.get(index)
                {
                    let pivots = axis.distance_squared(x) > 1.0e-6;
                    let [width, height, _] = shape.size;
                    if width * height > largest
                        && (pivots || origin.distance_squared(pose.w_axis) > 1.0e-8)
                    {
                        largest = width * height;
                        door.moving_leaf = Some((index, pivots));
                    }
                }
            }
        }
        door.colliders = door.sample(progress);
        Ok(door)
    }

    fn sample(&mut self, progress: f32) -> Vec<DoorCollider> {
        let _changed = self.animator.sample_fraction(&self.def.clip, progress);
        self.def
            .boxes
            .iter()
            .filter_map(|shape| {
                let matrix = self
                    .transform
                    .mul_mat4(&self.animator.node_global(&shape.node)?);
                let x = matrix.transform_vector3(Vec3::X);
                let scale = x.length();
                let direction = Vec3::new(x.x / scale, x.y / scale, x.z / scale);
                let center = matrix.transform_point3(Vec3::from(shape.center));
                let [sx, sy, sz] = shape.size;
                let size = Vec3::new(sx * scale, sy * scale, sz * scale);
                let hinge = Vec3::new(
                    (-direction.x).mul_add(size.x * 0.5, center.x),
                    size.y.mul_add(-0.5, center.y),
                    (-direction.z).mul_add(size.x * 0.5, center.z),
                );
                Some(DoorCollider::from_pose(
                    hinge.into(),
                    [direction.x, direction.z],
                    size.x,
                    size.z,
                    size.y,
                ))
            })
            .collect()
    }

    /// Reject fixed housing intersections and the entire panel sweep. Since
    /// overhead geometry is immutable, later obstruction probes need only
    /// consider live actors and the ordinary dynamic collision sources.
    fn validate_shutter(
        &mut self,
        prop: &PropDef,
        model: &PropModel,
        structure: &[crate::engine::level::PhysicalPatch],
    ) -> Result<(), String> {
        let motion = shutter::motion(model, &self.def.clip, prop.rotation_degrees)?;
        let mut envelopes = self.colliders.clone();
        let keys = [0.0, 1.0]
            .into_iter()
            .chain(
                motion
                    .channels
                    .iter()
                    .flat_map(|channel| channel.times.iter().map(|time| *time / self.duration)),
            )
            .collect::<Vec<_>>();
        for key in keys {
            for (span, pose) in envelopes.iter_mut().zip(self.sample(key)) {
                shutter::include_pose(span, &pose)?;
            }
        }
        if envelopes
            .iter()
            .any(|leaf| structure.iter().any(|slab| shutter::intersects(slab, leaf)))
        {
            return Err(format!(
                "{}: shutter housing or swept grille intersects a ceiling or floor slab",
                self.id
            ));
        }
        Ok(())
    }

    pub fn request(&mut self, clip: &str, toggle: bool) -> bool {
        if clip != self.def.clip {
            return false;
        }
        self.request_end(!toggle || self.target < 0.5)
    }

    /// Shared door actions and legacy clip actions use the same lock and clock.
    pub fn request_end(&mut self, open: bool) -> bool {
        if open && self.locked {
            return false;
        }
        let target = if open { 1.0 } else { 0.0 };
        let changed = (self.target - target).abs() > 1.0e-6;
        self.target = target;
        changed
    }

    pub fn toggle(&mut self) -> bool {
        self.request_end(self.target < 0.5)
    }

    pub const fn set_locked(&mut self, locked: bool) -> bool {
        let changed = self.locked != locked;
        self.locked = locked;
        changed
    }

    #[must_use]
    pub fn status(&self) -> DoorStatus {
        let phase = if self.is_moving() {
            if self.target > self.progress {
                DoorPhase::Opening
            } else {
                DoorPhase::Closing
            }
        } else if self.progress > 0.5 {
            DoorPhase::Open
        } else {
            DoorPhase::Closed
        };
        DoorStatus {
            phase,
            locked: self.locked,
            obstructed: self.obstructed,
            angle: None,
            progress: Some(self.progress),
        }
    }

    pub fn reset(&mut self) {
        self.progress = if self.def.initial_open { 1.0 } else { 0.0 };
        self.target = self.progress;
        self.locked = self.def.locked;
        self.obstructed = false;
        self.colliders = self.sample(self.progress);
    }

    #[must_use]
    pub fn cue(&self) -> PoseCue {
        PoseCue::Sample {
            name: self.def.clip.clone(),
            progress: self.progress,
        }
    }

    #[must_use]
    pub fn colliders(&self) -> &[DoorCollider] {
        &self.colliders
    }

    /// Accepted collider pose and whether the leaf pivots between endpoints.
    pub(crate) fn moving_leaf(&self) -> Option<(&DoorCollider, bool)> {
        let (index, pivots) = self.moving_leaf?;
        self.colliders.get(index).map(|leaf| (leaf, pivots))
    }

    #[must_use]
    pub fn is_moving(&self) -> bool {
        (self.target - self.progress).abs() > 1.0e-6
    }

    /// Bounded explicit diagnostic, never emitted by ordinary frame updates.
    #[must_use]
    pub fn diagnostics(&self) -> serde_json::Value {
        serde_json::json!({"id":self.id,"clip":self.def.clip,"progress":self.progress,
            "target":self.target,"obstructed":self.obstructed, "locked":self.locked, "phase":self.status().phase.name(),
            "boxes":self.colliders.iter().map(|leaf| serde_json::json!({
                "hinge":[leaf.hinge_x,leaf.hinge_y,leaf.hinge_z],
                "direction":[leaf.dir_x,leaf.dir_z],"size":[leaf.width,leaf.height,leaf.thickness]
            })).collect::<Vec<_>>()})
    }

    /// At most 5 ms of clip time per prospective probe. A hitch consumes at
    /// most 100 ms rather than skipping solid poses. Stop at an obstruction;
    /// retargeting always starts at the last accepted fraction.
    pub fn advance(&mut self, delta: f32, mut blocked: impl FnMut(&DoorCollider) -> bool) -> bool {
        if !delta.is_finite() || delta <= 0.0 {
            return false;
        }
        let intended = (self.target - self.progress)
            .abs()
            .min(delta.min(0.1) / self.duration);
        let direction = (self.target - self.progress).signum();
        let mut remaining = intended;
        let mut moved = false;
        for _ in 0_u8..32 {
            if remaining <= 1.0e-7 {
                break;
            }
            let step = remaining.min(0.005 / self.duration);
            let candidate = direction.mul_add(step, self.progress).clamp(0.0, 1.0);
            let shapes = self.sample(candidate);
            if shapes
                .iter()
                .zip(&self.colliders)
                .any(|(next, current)| next != current && blocked(next))
            {
                self.obstructed = true;
                // The sampler is scratch; the accepted collider/visual fraction
                // remains unchanged until the entire mechanism can move.
                return moved;
            }
            self.progress = candidate;
            self.colliders = shapes;
            self.obstructed = false;
            moved = true;
            remaining -= step;
        }
        moved
    }
}

/// Canonical authored placement defaults. Runtime still loads explicit level data.
#[must_use]
pub fn preset(model: &str) -> Option<serde_json::Value> {
    let source = match model {
        "laboratory:chamber_door" => {
            include_str!("../../../assets/environments/laboratory/props/chamber_door.json")
        }
        "core:hollow_metal_exit_door_single" => {
            include_str!("../../../assets/shared/doors/hollow_metal_exit_door_single.json")
        }
        "core:hollow_metal_exit_door_double" => {
            include_str!("../../../assets/shared/doors/hollow_metal_exit_door_double.json")
        }
        "mall:security_shutter" => {
            include_str!("../../../assets/environments/mall/props/security_shutter.json")
        }
        _ => return None,
    };
    serde_json::from_str(source).ok()
}
