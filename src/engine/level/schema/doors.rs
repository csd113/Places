//! Door leaf definitions, finish choices and frame resolution against openings.

use crate::engine::level::{ComponentDef, EventBindingDef, LevelDef, LevelSurfaces, WallAxis};
use serde::{Deserialize, Serialize};

/// Which way a door leaf swings about its hinge, seen from above with the
/// closed leaf running from the hinge to the latch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DoorSwing {
    /// Positive rotation about the hinge: the latch moves to the hinge's left.
    #[default]
    Left,
    /// Negative rotation about the hinge: the latch moves to the hinge's right.
    Right,
}

/// A door's initial state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DoorStartState {
    /// The leaf begins closed (angle 0).
    #[default]
    Closed,
    /// The leaf begins fully open (angle `swing_degrees`).
    Open,
}

/// What a door does when its sweep meets the player or solid geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DoorObstruction {
    /// Hold the current angle; resume when the obstruction clears.
    #[default]
    Stop,
    /// Reverse direction once per obstruction.
    Reverse,
}

/// The door's visual build: an interior painted leaf or a sauna leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DoorKind {
    /// A white painted interior door with a round brass handle.
    #[default]
    Interior,
    /// A wooden-framed sauna door with a glass panel and a wooden handle.
    Sauna,
    /// Flat commercial laminate leaf with compact metal latch and jambs.
    Restroom,
}

/// Material a door kind uses when the map authors no override.
pub struct DoorMaterials {
    /// The moving leaf's material.
    pub slab: &'static str,
    /// The static frame's material.
    pub frame: &'static str,
    /// The handle's material.
    pub handle: &'static str,
}

/// The glass a sauna leaf's panel uses.
pub const SAUNA_DOOR_GLASS_MATERIAL: &str = "core:glass_window_clear_01";

/// Liner depth a door draws when no wall opening resolves for its leaf.
///
/// A door with a resolved wall uses that wall's thickness instead, so this is
/// only the fallback for a leaf standing in geometry the frame resolver cannot
/// see (a fixture, a hand-cut hall). In metres.
pub const STANDALONE_DOOR_FRAME_DEPTH_M: f32 = 0.12;

/// Upper bound on an authored [`DoorDef::frame_depth`], in metres.
pub const MAX_DOOR_FRAME_DEPTH_M: f32 = 2.0;

/// The wall tunnel a door leaf is installed in: what the frame build needs.
///
/// The door's frame is a reveal liner that runs the whole tunnel plus casings
/// on the tunnel's two end faces, so both numbers below come from the map (or
/// from explicit authoring on the leaf) rather than from a per-level
/// constant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DoorFrame {
    /// Total depth of the reveal liner along the leaf's closed normal, in
    /// metres.
    pub depth: f32,
    /// Signed offset of the tunnel's centre from the leaf's centre plane,
    /// measured along the leaf's closed normal (hinge space `+Z`), in metres.
    pub center: f32,
}

impl DoorFrame {
    /// The frame of a leaf with no resolved wall: the liner only just clears
    /// the leaf so both casings still show.
    #[must_use]
    pub fn standalone(thickness: f32) -> Self {
        Self {
            depth: STANDALONE_DOOR_FRAME_DEPTH_M.max(thickness + 0.04),
            center: 0.0,
        }
    }

    /// The tunnel's two end planes in hinge space, low `z` first.
    #[must_use]
    pub fn span(&self) -> (f32, f32) {
        let half = self.depth.abs() * 0.5;
        (self.center - half, self.center + half)
    }
}

/// The default material set for one door kind.
#[must_use]
pub const fn door_materials(kind: DoorKind) -> DoorMaterials {
    match kind {
        DoorKind::Interior => DoorMaterials {
            slab: "home:door_white_01",
            frame: "home:baseboard_white_01",
            handle: "core:metal_brass_01",
        },
        DoorKind::Sauna => DoorMaterials {
            slab: "home:sauna_wood_01",
            frame: "home:baseboard_wood_01",
            handle: "home:sauna_wood_01",
        },
        DoorKind::Restroom => DoorMaterials {
            slab: "arcade:restroom_partition_01",
            frame: "core:metal_brushed_01",
            handle: "core:metal_brushed_01",
        },
    }
}

/// One interactive door leaf.
///
/// A door is placed by its **hinge edge**: `(x, y, z)` is the bottom of the
/// hinge jamb, `rotation_degrees` aims the closed leaf (0 runs toward `+X`,
/// 90 toward `-Z`), and the leaf extends `width` metres from the hinge along
/// that direction. `swing_degrees` and `open_direction` describe where it goes
/// when it opens. The wall opening that the door fills is authored separately
/// on the wall, exactly like any other opening; validation proves the closed
/// leaf does not start inside a solid.
///
/// ```json
/// { "id": "office_door", "x": 2.0, "y": 0.0, "z": 0.15,
///   "rotation_degrees": 0.0, "width": 0.9, "height": 2.1, "thickness": 0.045,
///   "open_direction": "left", "swing_degrees": 90.0,
///   "open_speed_degrees": 120.0, "initial_state": "closed",
///   "components": [ { "component": "interactable" } ],
///   "bindings": [ { "on": "interact", "actions": [ { "action": "toggle" } ] } ] }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DoorDef {
    /// Stable entity id: the name triggers and switches address.
    pub id: String,
    /// World X of the hinge edge.
    pub x: f32,
    /// Height of the leaf's bottom above the walkable floor under the hinge.
    #[serde(default)]
    pub y: f32,
    /// World Z of the hinge edge.
    pub z: f32,
    /// Yaw of the closed leaf in degrees (0 runs toward `+X`, 90 toward `-Z`).
    #[serde(default)]
    pub rotation_degrees: f32,
    /// Leaf width, in metres, from the hinge to the latch edge.
    pub width: f32,
    /// Leaf height, in metres.
    pub height: f32,
    /// Leaf thickness, in metres.
    #[serde(default = "default_door_thickness_m")]
    pub thickness: f32,
    /// Which way the leaf swings.
    #[serde(default)]
    pub open_direction: DoorSwing,
    /// Choose the swing away from the interacting occupant when opening from
    /// closed. Scripted opens without an occupant use `open_direction`.
    #[serde(default)]
    pub bidirectional: bool,
    /// Opening angle, in degrees. Negative means the opposite swing.
    #[serde(default = "default_door_swing_degrees")]
    pub swing_degrees: f32,
    /// Angular speed while opening, in degrees per second.
    #[serde(default = "default_door_speed_degrees")]
    pub open_speed_degrees: f32,
    /// Angular speed while closing. Defaults to `open_speed_degrees`.
    #[serde(default)]
    pub close_speed_degrees: Option<f32>,
    /// Authored starting state.
    #[serde(default)]
    pub initial_state: DoorStartState,
    /// True starts the leaf locked: it refuses to open (and reports the refusal
    /// once) until an `unlock` action runs.
    #[serde(default)]
    pub locked: bool,
    /// A paid Horde leaf is purchased once, in ascending price order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horde_price: Option<std::num::NonZeroU16>,
    /// Typed components this leaf carries. A manually interactable door authors
    /// an `interactable` component and its own `on: "interact"` binding; an
    /// externally controlled door carries neither.
    #[serde(default)]
    pub components: Vec<ComponentDef>,
    /// What this leaf's events do.
    #[serde(default)]
    pub bindings: Vec<EventBindingDef>,
    /// What happens when the sweep is obstructed.
    #[serde(default)]
    pub obstruction: DoorObstruction,
    /// Visual build.
    #[serde(default)]
    pub kind: DoorKind,
    /// Slab material override.
    #[serde(default)]
    pub material: Option<String>,
    /// Frame material override.
    #[serde(default)]
    pub frame_material: Option<String>,
    /// Handle material override.
    #[serde(default)]
    pub handle_material: Option<String>,
    /// Explicit depth of this leaf's frame reveal liner, in metres.
    ///
    /// The frame is a liner through the wall the leaf is installed in, with a
    /// casing on each end face. That tunnel is normally resolved from the wall
    /// opening the leaf fills; a leaf whose visible tunnel is built by
    /// something the resolver cannot see (a façade doorway panel in front of
    /// the wall, for example) authors the real depth here. `None` keeps the
    /// resolved wall.
    #[serde(default)]
    pub frame_depth: Option<f32>,
    /// Explicit offset of the frame liner's centre from the leaf's centre
    /// plane, along the leaf's closed normal, in metres.
    ///
    /// The sign follows hinge space: a leaf whose tunnel is mostly on its
    /// `+Z` side authors a positive value. `None` centres the liner on the
    /// resolved wall.
    #[serde(default)]
    pub frame_center: Option<f32>,
}

const fn default_door_thickness_m() -> f32 {
    0.045
}
const fn default_door_swing_degrees() -> f32 {
    90.0
}
const fn default_door_speed_degrees() -> f32 {
    120.0
}

impl DoorDef {
    /// Resolved close speed: the authored value, else the open speed.
    #[must_use]
    pub fn close_speed(&self) -> f32 {
        self.close_speed_degrees
            .filter(|speed| speed.is_finite() && *speed > 0.0)
            .unwrap_or(self.open_speed_degrees)
    }

    /// Signed swing in degrees: positive for a left-hand swing.
    #[must_use]
    pub fn signed_swing(&self) -> f32 {
        match self.open_direction {
            DoorSwing::Left => self.swing_degrees,
            DoorSwing::Right => -self.swing_degrees,
        }
    }

    /// The door's base world Y: the walkable floor under the hinge plus `y`.
    #[must_use]
    pub fn base_y(&self, level: &LevelDef) -> f32 {
        LevelSurfaces::new(level)
            .floor_y_at(self.x, self.z)
            .unwrap_or(0.0)
            + self.y
    }

    /// The closed leaf's direction in world `(x, z)`: a unit vector.
    #[must_use]
    pub fn closed_direction(&self) -> (f32, f32) {
        let yaw = self.rotation_degrees.to_radians();
        (yaw.cos(), -yaw.sin())
    }

    /// The leaf's current direction at `angle_degrees` of opening.
    #[must_use]
    pub fn direction_at(&self, angle_degrees: f32) -> (f32, f32) {
        let yaw = (self.rotation_degrees + angle_degrees).to_radians();
        (yaw.cos(), -yaw.sin())
    }

    /// The closed leaf's normal in world `(x, z)`: a unit vector along hinge
    /// space `+Z`, the direction the frame's liner is measured along.
    #[must_use]
    pub fn closed_normal(&self) -> (f32, f32) {
        let yaw = self.rotation_degrees.to_radians();
        (yaw.sin(), yaw.cos())
    }
}

impl LevelDef {
    /// The wall tunnel this leaf is installed in.
    ///
    /// A door is placed by its hinge and its wall opening is authored
    /// separately, so the two are matched here: the walls whose footprint
    /// contains the closed leaf's midpoint and whose walk-through opening
    /// overlaps the leaf span decide the tunnel's depth and its offset from the
    /// leaf plane. An explicit [`DoorDef::frame_depth`] /
    /// [`DoorDef::frame_center`] overrides the resolved value, which is how a
    /// leaf whose visible reveal is built by a prop (an outdoor doorway panel)
    /// gets a frame that reaches the surface the player actually sees.
    ///
    /// The result is stable for a given level and leaf: walls are searched in
    /// authored order and the first match wins.
    #[must_use]
    pub fn door_frame(&self, def: &DoorDef) -> DoorFrame {
        let mut frame = self
            .resolved_door_wall_frame(def)
            .unwrap_or_else(|| DoorFrame::standalone(def.thickness));
        if let Some(depth) = def
            .frame_depth
            .filter(|value| value.is_finite() && *value > 0.0)
        {
            frame.depth = depth;
        }
        if let Some(center) = def.frame_center.filter(|value| value.is_finite()) {
            frame.center = center;
        }
        frame
    }

    /// The frame resolved from the wall opening the leaf fills, if one matches.
    fn resolved_door_wall_frame(&self, def: &DoorDef) -> Option<DoorFrame> {
        let (dir_x, dir_z) = def.closed_direction();
        let (normal_x, normal_z) = def.closed_normal();
        let half = def.width * 0.5;
        let mid = (dir_x.mul_add(half, def.x), dir_z.mul_add(half, def.z));
        let leaf_end = (
            dir_x.mul_add(def.width, def.x),
            dir_z.mul_add(def.width, def.z),
        );
        for wall in &self.walls {
            let (x0, x1) = (
                wall.x.min(wall.x + wall.width),
                wall.x.max(wall.x + wall.width),
            );
            let (z0, z1) = (
                wall.z.min(wall.z + wall.depth),
                wall.z.max(wall.z + wall.depth),
            );
            let margin = 0.05;
            if mid.0 < x0 - margin
                || mid.0 > x1 + margin
                || mid.1 < z0 - margin
                || mid.1 > z1 + margin
            {
                continue;
            }
            let axis = wall.axis();
            let (leaf_lo, leaf_hi) = match axis {
                WallAxis::X => (def.x.min(leaf_end.0), def.x.max(leaf_end.0)),
                WallAxis::Z => (def.z.min(leaf_end.1), def.z.max(leaf_end.1)),
            };
            // The opening must admit the leaf: a walk-through kind that the
            // leaf's own base stands at or above. A raised doorway whose sill
            // meets a raised floor (the pool-side sauna leaf is the maintained
            // example) still frames the leaf; a window or a high vent does not.
            let leaf_base = def.base_y(self);
            let filled = wall.openings.iter().any(|opening| {
                if !opening.accepts_door_leaf() {
                    return false;
                }
                if opening.bottom(wall.y) > leaf_base + 1e-3 {
                    return false;
                }
                let (open_lo, open_hi) = match axis {
                    WallAxis::X => (x0 + opening.offset, x0 + opening.end()),
                    WallAxis::Z => (z0 + opening.offset, z0 + opening.end()),
                };
                let overlap = leaf_hi.min(open_hi) - leaf_lo.max(open_lo);
                overlap >= def.width.min(opening.width) * 0.5
            });
            if !filled {
                continue;
            }
            // The wall's extent along the leaf's normal is the tunnel depth;
            // its centre's signed distance from the hinge is the liner offset.
            let depth = normal_x
                .abs()
                .mul_add(wall.width.abs(), normal_z.abs() * wall.depth.abs());
            if !depth.is_finite() || depth <= 0.0 {
                continue;
            }
            let wall_mid = (f32::midpoint(x0, x1), f32::midpoint(z0, z1));
            let center = (wall_mid.0 - def.x).mul_add(normal_x, (wall_mid.1 - def.z) * normal_z);
            return Some(DoorFrame {
                depth,
                center: if center.is_finite() { center } else { 0.0 },
            });
        }
        None
    }
}

impl Default for DoorDef {
    fn default() -> Self {
        Self {
            id: String::new(),
            x: 0.0,
            y: 0.0,
            z: 0.0,
            rotation_degrees: 0.0,
            width: 0.9,
            height: 2.1,
            thickness: default_door_thickness_m(),
            open_direction: DoorSwing::default(),
            bidirectional: false,
            swing_degrees: default_door_swing_degrees(),
            open_speed_degrees: default_door_speed_degrees(),
            close_speed_degrees: None,
            initial_state: DoorStartState::default(),
            locked: false,
            horde_price: None,
            components: Vec::new(),
            bindings: Vec::new(),
            obstruction: DoorObstruction::default(),
            kind: DoorKind::default(),
            material: None,
            frame_material: None,
            handle_material: None,
            frame_depth: None,
            frame_center: None,
        }
    }
}

/// Hard cap on the doors one level may declare.
///
/// A door draws its frame and its leaf as two dynamic objects (the moving
/// geometry path), and one level's dynamic scene is bounded by
/// [`crate::engine::render::MAX_DYNAMIC_OBJECTS`]. The complete 64-door pair
/// budget consumes 128 of the 256 runtime slots, leaving the former 128-slot
/// allowance for elevators and other runtime entities. Ordinary items retain
/// their own `MAX_ITEM_BODIES` slots, and LAN replication keeps its separate
/// 128 combined ordinary/animated door cap.
pub const MAX_LEVEL_DOORS: u64 = 64;
/// Largest door dimension (width, height or thickness) in metres.
pub const MAX_DOOR_DIMENSION_M: f32 = 12.0;
/// Smallest meaningful opening swing, in degrees.
pub const MIN_DOOR_SWING_DEGREES: f32 = 5.0;
/// Largest opening swing, in degrees.
pub const MAX_DOOR_SWING_DEGREES: f32 = 179.0;
/// Largest angular door speed, in degrees per second.
pub const MAX_DOOR_SPEED_DEGREES: f32 = 720.0;
