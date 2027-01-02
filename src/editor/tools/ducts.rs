//! Explicit, reversible joins for the six delivered decorative duct models.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use glam::{EulerRot, Mat3, Quat, Vec3};
use serde::Deserialize;

use crate::editor::App;
use crate::editor::actions::Popup;
use crate::editor::document::{Document, EditRevision, ObjectId, PreparedEdit, Transform};
use crate::editor::ui::{self, Action, Hit, Paint};
use crate::engine::assets::AssetCatalog;
use crate::engine::level::{LevelDef, LevelSurfaces, PROP_FALLBACK_SIZE, PropDef};

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Port {
    position: [f32; 3],
    outward_normal: [f32; 3],
    height_axis: [f32; 3],
}

type Kit = BTreeMap<String, [Port; 2]>;

fn kit() -> Result<&'static Kit, String> {
    static KIT: OnceLock<Result<Kit, String>> = OnceLock::new();
    KIT.get_or_init(|| {
        serde_json::from_str(include_str!("duct_join_metadata.json"))
            .map_err(|error| format!("Cannot read duct connector metadata: {error}"))
    })
    .as_ref()
    .map_err(Clone::clone)
}

pub(in crate::editor) fn supported(model: &str) -> bool {
    kit().is_ok_and(|data| data.contains_key(model))
}

#[derive(Clone, Copy)]
pub(in crate::editor) struct WorldPort {
    pub position: Vec3,
    pub normal: Vec3,
    pub height: Vec3,
}

pub(in crate::editor) struct Guide {
    pub id: ObjectId,
    pub ports: [WorldPort; 2],
}

pub(in crate::editor) fn guides(level: &LevelDef) -> Vec<Guide> {
    level
        .props
        .iter()
        .enumerate()
        .filter_map(|(index, prop)| {
            world_ports(level, prop).ok().map(|ports| Guide {
                id: ObjectId::Prop(index),
                ports,
            })
        })
        .collect()
}

fn local_ports(prop: &PropDef) -> Result<&'static [Port; 2], String> {
    if prop.span.is_some() || prop.float.is_some() || prop.is_physics_movable() {
        return Err(
            "Duct joins need ordinary fixed props without fitted spans or floating poses".into(),
        );
    }
    kit()?
        .get(&prop.model)
        .ok_or_else(|| "Select a utility HVAC duct first".into())
}

fn world_ports(level: &LevelDef, prop: &PropDef) -> Result<[WorldPort; 2], String> {
    let local = local_ports(prop)?;
    let floor = LevelSurfaces::new(level)
        .floor_y_at(prop.x, prop.z)
        .unwrap_or(0.0);
    let transform = prop.placement_matrix(floor);
    let rotation = prop.orientation();
    Ok(local.map(|port| WorldPort {
        position: transform.transform_point3(Vec3::from_array(port.position)),
        normal: rotation.mul_vec3(Vec3::from_array(port.outward_normal)),
        height: rotation.mul_vec3(Vec3::from_array(port.height_axis)),
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Command {
    Open,
    End,
    Target(bool),
    Face(usize),
    Snap,
    Apply,
    Edit,
}

struct Target {
    index: usize,
    end: usize,
    model: String,
    port: WorldPort,
    scale: f32,
}

pub(in crate::editor) struct Draft {
    index: usize,
    end: usize,
    target: usize,
    targets: Vec<Target>,
    proposed: Transform,
    expected: EditRevision,
    prepared: Option<Box<PreparedEdit>>,
    preview: bool,
}

impl Draft {
    fn change_target(&mut self, next: bool) {
        self.target = if next {
            self.target
                .saturating_add(1)
                .checked_rem(self.targets.len())
                .unwrap_or(0)
        } else {
            self.target
                .checked_sub(1)
                .unwrap_or_else(|| self.targets.len().saturating_sub(1))
        };
    }

    fn new(app: &App) -> Result<Self, String> {
        let document = app.document.as_ref().ok_or("Open a project first")?;
        let Some(ObjectId::Prop(index)) = app.selected else {
            return Err("Select a utility HVAC duct first".into());
        };
        if !app.editable(ObjectId::Prop(index)) {
            return Err("Show and unlock the duct before editing its pose.".into());
        }
        let prop = document
            .level()
            .props
            .get(index)
            .ok_or("The duct no longer exists")?;
        let ports = world_ports(document.level(), prop)?;
        let mut targets = Vec::new();
        for (other_index, other) in document.level().props.iter().enumerate() {
            if other_index == index
                || !app
                    .focus
                    .included(document.level(), ObjectId::Prop(other_index))
            {
                continue;
            }
            if let Ok(other_ports) = world_ports(document.level(), other) {
                for (end, port) in other_ports.into_iter().enumerate() {
                    targets.push(Target {
                        index: other_index,
                        end,
                        model: other.model.clone(),
                        port,
                        scale: other.scale,
                    });
                }
            }
        }
        targets.sort_by(|a, b| {
            a.port
                .position
                .distance_squared(ports[0].position)
                .total_cmp(&b.port.position.distance_squared(ports[0].position))
        });
        Ok(Self {
            index,
            end: 0,
            target: 0,
            targets,
            proposed: document.transform(ObjectId::Prop(index))?,
            expected: document.revision(),
            prepared: None,
            preview: false,
        })
    }
}

fn orientation(pose: Transform) -> Quat {
    Quat::from_euler(
        EulerRot::YXZ,
        pose.yaw_degrees.to_radians(),
        pose.pitch_degrees.to_radians(),
        pose.roll_degrees.to_radians(),
    )
}

fn face_pose(prop: &PropDef, draft: &Draft, axis: usize) -> Result<Transform, String> {
    let direction = [
        Vec3::X,
        Vec3::NEG_X,
        Vec3::Z,
        Vec3::NEG_Z,
        Vec3::Y,
        Vec3::NEG_Y,
    ]
    .get(axis)
    .copied()
    .ok_or("Unknown duct direction")?;
    let port = local_ports(prop)?
        .get(draft.end)
        .ok_or("Unknown connector end")?;
    let current = orientation(draft.proposed);
    let normal = current.mul_vec3(Vec3::from_array(port.outward_normal));
    if normal.abs_diff_eq(direction, f32::EPSILON) {
        return Ok(draft.proposed);
    }
    Ok(rotation_pose(
        draft.proposed,
        Quat::from_rotation_arc(normal, direction).mul_quat(current),
    ))
}

fn rotation_pose(mut pose: Transform, rotation: Quat) -> Transform {
    let (yaw, pitch, roll) = rotation.to_euler(EulerRot::YXZ);
    pose.yaw_degrees = yaw.to_degrees();
    pose.pitch_degrees = pitch.to_degrees();
    pose.roll_degrees = roll.to_degrees();
    pose
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "Validated finite metre-space orthonormal connector frames use bounded floating-point geometry."
)]
fn snap_pose(
    level: &LevelDef,
    prop: &PropDef,
    end: usize,
    target: &Target,
    pose: Transform,
) -> Result<Transform, String> {
    if (prop.scale - target.scale).abs() > 0.0001 {
        return Err(
            "Connected ducts need matching scales; set Scale in Pose before joining".into(),
        );
    }
    let port = local_ports(prop)?.get(end).ok_or("Unknown connector end")?;
    let n = Vec3::from_array(port.outward_normal);
    let h = Vec3::from_array(port.height_axis);
    let source = Quat::from_mat3(&Mat3::from_cols(n, h, n.cross(h)));
    let normal = -target.port.normal;
    let mut rotations = [Quat::IDENTITY; 2];
    for (slot, height) in rotations
        .iter_mut()
        .zip([target.port.height, -target.port.height])
    {
        *slot = (Quat::from_mat3(&Mat3::from_cols(normal, height, normal.cross(height)))
            * source.conjugate())
        .normalize();
    }
    let preferred = orientation(pose);
    let rotation = rotations
        .into_iter()
        .max_by(|a, b| a.dot(preferred).abs().total_cmp(&b.dot(preferred).abs()))
        .ok_or("Missing connector frame")?;
    let origin =
        target.port.position - rotation.mul_vec3(Vec3::from_array(port.position)) * prop.scale;
    let floor = LevelSurfaces::new(level)
        .floor_y_at(origin.x, origin.z)
        .unwrap_or(0.0);
    let mut result = rotation_pose(pose, rotation);
    result.position = [origin.x, origin.y - floor, origin.z];
    Ok(result)
}

fn preview_bounds(
    level: &LevelDef,
    index: usize,
    target: Option<usize>,
    catalog: &AssetCatalog,
) -> Result<crate::engine::spatial::Aabb, String> {
    let surfaces = LevelSurfaces::new(level);
    let mut bounds = crate::engine::spatial::Aabb::EMPTY;
    for member in std::iter::once(index).chain(target) {
        let prop = level
            .props
            .get(member)
            .ok_or("The preview duct no longer exists")?;
        let floor = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
        let size = prop
            .size
            .or_else(|| catalog.placeable(&prop.model).and_then(|entry| entry.size))
            .unwrap_or(PROP_FALLBACK_SIZE);
        let occupied = prop.placement_bounds(floor, size);
        bounds.expand(occupied.min);
        bounds.expand(occupied.max);
    }
    Ok(bounds)
}

fn scene_preview(
    document: &Document,
    draft: &Draft,
    command: Command,
    proposed: Transform,
    catalog: &AssetCatalog,
) -> Result<(PreparedEdit, crate::engine::spatial::Aabb), String> {
    let preview = document.prepare_transform(ObjectId::Prop(draft.index), proposed)?;
    let target = if command == Command::Snap {
        draft.targets.get(draft.target).map(|choice| choice.index)
    } else {
        None
    };
    let bounds = preview_bounds(preview.level(), draft.index, target, catalog)?;
    Ok((preview, bounds))
}

impl App {
    pub(in crate::editor) fn duct_action(&mut self, action: Action) -> Result<bool, String> {
        let Action::Duct(command) = action else {
            return Ok(false);
        };
        if command == Command::Open {
            self.popup = Some(Popup::Duct(Box::new(Draft::new(self)?)));
            return Ok(true);
        }
        let Some(Popup::Duct(draft)) = &mut self.popup else {
            return Err("Open Duct joins first".into());
        };
        let document = self.document.as_mut().ok_or("Open a project first")?;
        let id = ObjectId::Prop(draft.index);
        if document.revision() != draft.expected || self.selected != Some(id) {
            if draft.prepared.take().is_some() {
                draft.preview = false;
                self.viewport.rebuild(document.level());
            }
            return Err("The scene or selection changed. Reopen Duct joins.".into());
        }
        if !self.focus.editable(document.raw(), id) || !self.focus.included(document.level(), id) {
            return Err("Show and unlock the duct before editing its pose.".into());
        }
        let prop = document
            .level()
            .props
            .get(draft.index)
            .ok_or("The duct no longer exists")?;
        let proposed = match command {
            Command::Edit => {
                draft.preview = false;
                return Ok(true);
            }
            Command::Open => return Err("Reopen Duct joins".into()),
            Command::End => {
                draft.end = usize::from(draft.end == 0);
                return Ok(true);
            }
            Command::Target(next) => {
                draft.change_target(next);
                return Ok(true);
            }
            Command::Face(axis) => face_pose(prop, draft, axis)?,
            Command::Snap => {
                let target = draft
                    .targets
                    .get(draft.target)
                    .ok_or("Place a second duct before joining ends")?;
                if !self
                    .focus
                    .included(document.level(), ObjectId::Prop(target.index))
                {
                    return Err(
                        "The target duct is hidden. Show it before previewing a join.".into(),
                    );
                }
                snap_pose(document.level(), prop, draft.end, target, draft.proposed)?
            }
            Command::Apply => {
                let previewed = draft.prepared.is_some();
                if let Some(edit) = draft.prepared.take()
                    && let Err(message) = document.commit_candidate(*edit)
                {
                    draft.preview = false;
                    draft.proposed = document.transform(id)?;
                    self.viewport.rebuild(document.level());
                    return Err(message);
                }
                let changed = document.revision() != draft.expected;
                self.popup = None;
                if changed {
                    self.changed();
                    self.status =
                        "Duct pose applied as one undo step. End arrows show outward directions."
                            .into();
                } else {
                    if previewed {
                        self.viewport.rebuild(document.level());
                    }
                    self.status = "Duct pose is unchanged.".into();
                }
                return Ok(true);
            }
        };
        let (preview, bounds) = scene_preview(document, draft, command, proposed, &self.catalog)?;
        self.viewport.rebuild_draft(preview.level());
        draft.proposed = proposed;
        draft.prepared = Some(Box::new(preview));
        draft.preview = true;
        self.viewport.frame_bounds(bounds);
        self.status = "Duct preview. Apply commits the pose and Cancel restores the original. Joins align same-scale flange faces.".into();
        Ok(true)
    }
}

pub(in crate::editor) fn draw(draft: &Draft, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let action = |command| Action::Duct(command);
    if draft.preview {
        draw_preview(vertices, hits);
        return;
    }
    // Keep the native viewport visible while previewing connector poses.
    ui::rect(
        vertices,
        [116.0, 45.0, 354.0, 194.0],
        [0.075, 0.11, 0.14, 0.96],
    );
    ui::text(
        vertices,
        "DUCT JOINS / decorative sheet metal",
        126.0,
        54.0,
        ui::INK,
        65,
    );
    ui::text(
        vertices,
        "A = green, B = pink; arrows point out of each end.",
        126.0,
        66.0,
        ui::MUTED,
        72,
    );
    ui::popup_button(
        vertices,
        hits,
        [126.0, 80.0, 150.0, 13.0],
        if draft.end == 0 {
            "Source end: A"
        } else {
            "Source end: B"
        },
        action(Command::End),
    );
    for (index, label) in ["+X", "-X", "+Z", "-Z", "Up", "Down"]
        .into_iter()
        .enumerate()
    {
        let slot = u16::try_from(index).unwrap_or(0);
        ui::popup_button(
            vertices,
            hits,
            [f32::from(slot).mul_add(55.0, 126.0), 100.0, 49.0, 13.0],
            label,
            action(Command::Face(index)),
        );
    }
    draw_targets(draft, vertices, hits);
}

fn draw_targets(draft: &Draft, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let action = |command| Action::Duct(command);
    if let Some(target) = draft.targets.get(draft.target) {
        ui::text(
            vertices,
            &format!(
                "Target {} of {} / prop {} / end {}",
                draft.target.saturating_add(1),
                draft.targets.len(),
                target.index.saturating_add(1),
                if target.end == 0 { "A" } else { "B" }
            ),
            126.0,
            125.0,
            ui::INK,
            65,
        );
        ui::text(vertices, &target.model, 126.0, 137.0, ui::MUTED, 65);
    } else {
        ui::text(
            vertices,
            "Place another duct to enable an end-to-end join.",
            126.0,
            125.0,
            ui::MUTED,
            65,
        );
    }
    for (x, label, command) in [
        (126.0, "< Target", Command::Target(false)),
        (238.0, "Target >", Command::Target(true)),
        (350.0, "Preview join", Command::Snap),
    ] {
        ui::button(
            vertices,
            hits,
            [x, 151.0, 101.0, 13.0],
            label,
            action(command),
            !draft.targets.is_empty(),
        );
    }
    ui::text(
        vertices,
        if draft.prepared.is_some() {
            "Apply the last preview, or choose a new direction or join."
        } else {
            "Choose an end, direction or target, then preview."
        },
        126.0,
        175.0,
        ui::INK,
        70,
    );
    ui::text(
        vertices,
        "Joins match scale and rectangular orientation; no resizing.",
        126.0,
        187.0,
        ui::MUTED,
        70,
    );
    ui::text(
        vertices,
        "Use Pose for free pitch/roll. Ducts are not crouch tunnels.",
        126.0,
        199.0,
        ui::MUTED,
        70,
    );
    ui::popup_button(
        vertices,
        hits,
        [126.0, 219.0, 158.0, 13.0],
        "Apply pose",
        action(Command::Apply),
    );
    ui::popup_button(
        vertices,
        hits,
        [296.0, 219.0, 158.0, 13.0],
        "Cancel",
        Action::ClosePopup,
    );
}

fn draw_preview(vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let action = |command| Action::Duct(command);
    ui::rect(
        vertices,
        [122.0, 207.0, 348.0, 31.0],
        [0.075, 0.11, 0.14, 1.0],
    );
    ui::text(
        vertices,
        "DUCT PREVIEW / source unchanged",
        130.0,
        211.0,
        ui::INK,
        65,
    );
    for (x, label, command) in [
        (130.0, "Edit joins", Command::Edit),
        (242.0, "Apply pose", Command::Apply),
    ] {
        ui::popup_button(
            vertices,
            hits,
            [x, 222.0, 105.0, 12.0],
            label,
            action(command),
        );
    }
    ui::popup_button(
        vertices,
        hits,
        [354.0, 222.0, 105.0, 12.0],
        "Cancel",
        Action::ClosePopup,
    );
}
