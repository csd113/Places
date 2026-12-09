//! Authored passenger-lift meshes. Gameplay remains the only transform owner.
use super::dynamic::{DynamicId, DynamicScene, SpawnOrientation};
use crate::engine::elevator::{
    CABIN_DOOR_Z, CALL_STATION_X, CALL_STATION_Y, DOOR_BUTTON_GLYPH, DOOR_LEAF_SEAL, Elevator,
    ElevatorDef, LANDING_DOOR_Z, MODEL_IDS, Stop, door_button_height, door_leaf_x,
    landing_wall_depth,
};
use crate::engine::gltf::{PropModel, PropSubmesh, PropVertex};
use crate::engine::lighting::attached_lights::DynamicLight;
use crate::engine::lighting::elevator::{
    cabin_light, frame_receiver_bounds, landing_light_probe, leaf_receiver_bounds,
};
use crate::engine::lighting::transport::TransportScene;
use crate::engine::loader::PropCatalog;
use crate::engine::materials::{MaterialAlpha, MaterialEmission, MaterialResponse};
use crate::engine::props::PropAssets;
use glam::{Quat, Vec3};

#[cfg(test)]
#[path = "../../tests/elevator_indicator.rs"]
mod tests;

/// Main rendered steel skin; collision intentionally retains wider stock.
/// The concealed centre seal projects to +.014 without covering the panel.
pub const LEAF_SURFACE_FRONT: f32 = -0.010;
pub const LEAF_SURFACE_BACK: f32 = 0.010;

// Fits only the brass housing and lens in the existing frame asset. The
// cabinet's own fascia is the backing if the landing has no wall here.
const INDICATOR_BACK: f32 = -0.130;
const INDICATOR_TOP: f32 = 2.57;
const FASCIA_FRONT: f32 = 0.020;
const FASCIA_TOP: f32 = 2.55;
// Keep the back face just inside the opaque support to avoid a coplanar draw.
const MOUNT_INSET: f32 = 0.001;
const CALL_STATION_BACK: f32 = -0.110;
const CALL_STATION_LEFT: f32 = -1.061;
const CALL_STATION_RIGHT: f32 = -0.859;
const CALL_STATION_BOTTOM: f32 = 0.979;
const CALL_STATION_TOP: f32 = 1.181;
const SEARCH_START: f32 = -0.35;

#[derive(Clone, Copy)]
struct FrameMount {
    y_shift: f32,
    depth: f32,
    call_depth: f32,
}

impl FrameMount {
    fn fit(elevator: &ElevatorDef, floor: f32, scene: Option<&TransportScene>) -> Self {
        let indicator = scene.and_then(|transport| Self::wall_depth(elevator, floor, transport));
        let call_depth = scene
            .and_then(|transport| {
                landing_wall_depth(elevator, floor, CALL_STATION_X, CALL_STATION_Y, transport)
            })
            .unwrap_or(0.0);
        indicator.map_or(
            Self {
                y_shift: FASCIA_TOP - INDICATOR_TOP,
                depth: FASCIA_FRONT,
                call_depth,
            },
            |depth| Self {
                y_shift: 0.0,
                depth,
                call_depth,
            },
        )
    }

    fn wall_depth(elevator: &ElevatorDef, floor: f32, scene: &TransportScene) -> Option<f32> {
        // Search in the same clear landing air used by the light receiver.
        // The support must cover the footprint above the door, including at
        // rotated landings and the shaped facade saved by editor placement.
        let mut nearest = FASCIA_FRONT;
        let mut furthest = SEARCH_START;
        for (x, y) in [(-0.10, 2.415), (0.10, 2.415), (-0.10, 2.565), (0.10, 2.565)] {
            let depth = landing_wall_depth(elevator, floor, x, y, scene)?;
            nearest = nearest.min(depth);
            furthest = furthest.max(depth);
        }
        (furthest - nearest <= MOUNT_INSET).then_some(furthest)
    }

    fn apply(self, frame: &mut PropModel) {
        let depth_shift = self.depth + MOUNT_INSET - INDICATOR_BACK;
        let call_shift = self.call_depth + MOUNT_INSET - CALL_STATION_BACK;
        for vertex in &mut frame.vertices {
            let [x, y, z] = vertex.pos;
            if x.abs() <= 0.11 && (2.40..=2.58).contains(&y) && z < 0.0 {
                vertex.pos = [x, y + self.y_shift, z + depth_shift];
            } else if (CALL_STATION_LEFT..=CALL_STATION_RIGHT).contains(&x)
                && (CALL_STATION_BOTTOM..=CALL_STATION_TOP).contains(&y)
                && z < 0.0
            {
                vertex.pos[2] += call_shift;
            }
        }
    }

    const fn identity(self) -> [u32; 3] {
        [
            self.y_shift.to_bits(),
            self.depth.to_bits(),
            self.call_depth.to_bits(),
        ]
    }
}

struct Models {
    cabins: Vec<Option<PropModel>>,
    frames: Vec<([u32; 3], PropModel)>,
    frame_slots: Vec<Option<usize>>,
    leaf: PropModel,
}

impl Models {
    fn load(
        catalog: &PropCatalog,
        assets: &mut PropAssets,
        elevator: &ElevatorDef,
        scene: Option<&TransportScene>,
    ) -> Result<Self, String> {
        let mut resolved = Vec::with_capacity(MODEL_IDS.len());
        for id in MODEL_IDS {
            let path = catalog
                .assets()
                .get(id)
                .and_then(|entry| entry.model.as_deref())
                .ok_or_else(|| format!("Elevator model {id} is absent from the catalog"))?;
            resolved.push(assets.resolve(path)?);
        }
        let [cabin, frame, leaf, button] = resolved.as_slice() else {
            return Err("Missing manufactured elevator part".into());
        };
        let mut cabins = Vec::with_capacity(elevator.stops.len());
        let mut frames: Vec<([u32; 3], PropModel)> = Vec::new();
        let mut frame_slots = Vec::with_capacity(elevator.stops.len());
        for (landing, stop) in elevator.stops.iter().enumerate() {
            if !stop.is_landing() {
                cabins.push(None);
                frame_slots.push(None);
                continue;
            }
            cabins.push(Some(attach_buttons(
                cabin.model.clone(),
                &button.model,
                &elevator.stops,
                landing,
                elevator.disabled_basement,
            )?));
            let mount = FrameMount::fit(elevator, stop.y, scene);
            let key = mount.identity();
            let frame_slot = frames
                .iter()
                .position(|(identity, _)| *identity == key)
                .unwrap_or_else(|| {
                    let index = frames.len();
                    let mut model = frame.model.clone();
                    mount.apply(&mut model);
                    frames.push((key, model));
                    index
                });
            frame_slots.push(Some(frame_slot));
        }
        Ok(Self {
            cabins,
            frames,
            frame_slots,
            leaf: leaf.model.clone(),
        })
    }
}

fn attach_buttons(
    mut cabin: PropModel,
    button: &PropModel,
    stops: &[Stop],
    current: usize,
    disabled_basement: bool,
) -> Result<PropModel, String> {
    if cabin.textures.len() != 1
        || button.textures.len() != 1
        || cabin.textures.first().map(|t| &t.rgba) != button.textures.first().map(|t| &t.rgba)
    {
        return Err("Elevator components must share the fitted PNG atlas".into());
    }
    let mut groups: Vec<(PropSubmesh, Vec<u16>)> = Vec::new();
    let mut collect = |model: &PropModel, vertex_offset: u16| -> Result<(), String> {
        for sub in &model.submeshes {
            let start = usize::try_from(sub.first_index)
                .map_err(|_conversion_error| "Invalid elevator index")?;
            let count = usize::try_from(sub.index_count)
                .map_err(|_conversion_error| "Invalid elevator index count")?;
            let end = start.checked_add(count).ok_or("Elevator index overflow")?;
            let source = model
                .indices
                .get(start..end)
                .ok_or("Invalid elevator primitive range")?;
            let existing = groups.iter().position(|(other, _)| {
                other.texture == sub.texture
                    && other.emission == sub.emission
                    && other.alpha == sub.alpha
                    && other.response == sub.response
            });
            let target = existing.unwrap_or_else(|| {
                groups.push((*sub, Vec::new()));
                groups.len().saturating_sub(1)
            });
            let (_, indices) = groups
                .get_mut(target)
                .ok_or("Missing elevator primitive group")?;
            for index in source {
                indices.push(
                    index
                        .checked_add(vertex_offset)
                        .ok_or("Elevator vertex budget exceeded")?,
                );
            }
        }
        Ok(())
    };
    collect(&cabin, 0)?;
    let destinations = stops
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != current)
        .enumerate()
        .map(|(row, (index, stop))| {
            let y = f32::from(u16::try_from(row).unwrap_or(0)) * 0.11;
            (y, Some(panel_symbol(&stop.label, index)))
        });
    let door = (
        1.58 - door_button_height(stops.len().saturating_sub(1)),
        Some(DOOR_BUTTON_GLYPH),
    );
    // Below the existing rows. Neither active hit targets nor landing indices move.
    let blank_y = door.0 + 0.11;
    let blank = disabled_basement.then_some((blank_y, None));
    for (y, glyph) in destinations.chain(std::iter::once(door)).chain(blank) {
        let offset = u16::try_from(cabin.vertices.len())
            .map_err(|_conversion_error| "Elevator vertex budget exceeded")?;
        collect(button, offset)?;
        cabin
            .vertices
            .extend(button.vertices.iter().copied().map(|mut vertex| {
                vertex.pos[1] -= y;
                if let Some(symbol) = glyph {
                    number_uv(&mut vertex.uv, symbol);
                } else {
                    let [u, v] = vertex.uv;
                    if (0.5..0.75).contains(&u) && (0.75..1.0).contains(&v) {
                        // Existing fitted atlas, plain margin of the first glyph cell.
                        vertex.uv = [0.506, 0.754];
                    }
                    for channel in vertex.color.iter_mut().take(3) {
                        *channel *= 0.46;
                    }
                }
                vertex
            }));
    }
    cabin.indices.clear();
    cabin.submeshes.clear();
    for (mut sub, indices) in groups {
        sub.first_index = u32::try_from(cabin.indices.len())
            .map_err(|_conversion_error| "Elevator index budget exceeded")?;
        sub.index_count = u32::try_from(indices.len())
            .map_err(|_conversion_error| "Elevator index budget exceeded")?;
        cabin.indices.extend(indices);
        cabin.submeshes.push(sub);
    }
    if disabled_basement {
        add_basement_letters(&mut cabin, blank_y)?;
    }
    cabin.triangles = cabin.indices.len() / 3;
    Ok(cabin)
}

/// Engraved text is geometry on the existing button, with no generated texture.
fn add_basement_letters(cabin: &mut PropModel, offset_y: f32) -> Result<(), String> {
    use crate::engine::render::font::{FONT_DATA, FONT_FIRST_CHAR};
    const PIXEL: f32 = 0.002_05;
    // A passenger sees the control from the cabin's local +Z side.
    const BUTTON_FRONT: f32 = 0.429;
    let first_index = u32::try_from(cabin.indices.len())
        .map_err(|_conversion_error| "Elevator index budget exceeded")?;
    for (column, letter) in (0_u16..).zip(b"BASEMENT") {
        let Some(rows) = FONT_DATA.get(usize::from(letter.saturating_sub(FONT_FIRST_CHAR))) else {
            continue;
        };
        for (row, bits) in (0_u16..).zip(rows) {
            for bit in 0_u16..8 {
                if bits & (0b1000_0000_u8 >> bit) == 0 {
                    continue;
                }
                let left =
                    f32::from(column.saturating_mul(8).saturating_add(bit)).mul_add(PIXEL, 0.874);
                let top = f32::from(row).mul_add(-PIXEL, 1.587 - offset_y);
                let right = left + PIXEL;
                let bottom = top - PIXEL;
                let start = u16::try_from(cabin.vertices.len())
                    .map_err(|_conversion_error| "Elevator letter vertex budget exceeded")?;
                let second = start
                    .checked_add(1)
                    .ok_or("Elevator letter index overflow")?;
                let third = start
                    .checked_add(2)
                    .ok_or("Elevator letter index overflow")?;
                let fourth = start
                    .checked_add(3)
                    .ok_or("Elevator letter index overflow")?;
                cabin.vertices.extend(
                    [
                        [left, top, BUTTON_FRONT],
                        [left, bottom, BUTTON_FRONT],
                        [right, bottom, BUTTON_FRONT],
                        [right, top, BUTTON_FRONT],
                    ]
                    .map(|pos| PropVertex {
                        pos,
                        normal: Some([0.0, 0.0, 1.0]),
                        color: [0.88, 0.84, 0.72, 1.0],
                        uv: [0.0, 0.0],
                    }),
                );
                cabin
                    .indices
                    .extend([start, second, third, start, third, fourth]);
            }
        }
    }
    let index_count = u32::try_from(cabin.indices.len())
        .map_err(|_conversion_error| "Elevator index budget exceeded")?
        .saturating_sub(first_index);
    cabin.submeshes.push(PropSubmesh {
        double_sided: false,
        response: MaterialResponse::NONE,
        material: 0,
        texture: None,
        emission: MaterialEmission::NONE,
        alpha: MaterialAlpha::OPAQUE,
        first_index,
        index_count,
    });
    Ok(())
}
/// Cabins and frames are placed at every authored landing for the whole ride.
pub fn fixed_landings(def: &ElevatorDef) -> impl Iterator<Item = (usize, &Stop, Vec3)> {
    def.stops
        .iter()
        .enumerate()
        .filter(|(_, stop)| stop.is_landing())
        .map(|(index, stop)| (index, stop, def.point(0.0, stop.y, 0.0)))
}

const LEAVES: [(f32, f32); 4] = [
    (-1.0, CABIN_DOOR_Z),
    (1.0, CABIN_DOOR_Z),
    (-1.0, LANDING_DOOR_Z),
    (1.0, LANDING_DOOR_Z),
];

struct LandingDraw {
    lift: usize,
    stop: usize,
    height: f32,
    base: [f32; 3],
    probe: [f32; 3],
    frame_bounds: Option<crate::engine::spatial::Aabb>,
    opening: f32,
    meshes: [Option<usize>; 6],
    objects: [Option<DynamicId>; 6],
    light: Option<DynamicLight>,
}

impl LandingDraw {
    fn positions(&self, def: &ElevatorDef) -> [[f32; 3]; 6] {
        let [first, second, third, fourth] = self.leaf_positions(def);
        [self.base, self.base, first, second, third, fourth]
    }

    fn leaf_positions(&self, def: &ElevatorDef) -> [[f32; 3]; 4] {
        LEAVES.map(|(side, z)| {
            def.point(door_leaf_x(side, self.opening), self.height, z)
                .into()
        })
    }

    fn receiver_bounds(&self) -> [Option<crate::engine::spatial::Aabb>; 6] {
        let bounds = |side| {
            Some(leaf_receiver_bounds(
                LEAF_SURFACE_FRONT,
                LEAF_SURFACE_BACK,
                door_leaf_x(side, self.opening),
            ))
        };
        let left = bounds(-1.0);
        let right = bounds(1.0);
        [None, self.frame_bounds, left, right, left, right]
    }

    fn set_leaf_supports(&self, scene: &mut DynamicScene, id: DynamicId) {
        let _supports = scene.set_lighting_supports(
            id,
            Some([self.probe; crate::engine::lighting::entity_receivers::ENTITY_LIGHTING_ANCHORS]),
        );
    }

    fn sync_opening(&mut self, scene: &mut DynamicScene, elevator: &Elevator) {
        let opening = elevator.landing_opening(self.stop);
        if opening.to_bits() == self.opening.to_bits() {
            return;
        }
        self.opening = opening;
        if let Some(enclosure) = self
            .light
            .as_mut()
            .and_then(|light| light.enclosure.as_mut())
        {
            enclosure.half_gap = door_leaf_x(1.0, opening) - DOOR_LEAF_SEAL;
        }
        for ((object, bounds), position) in self
            .objects
            .iter()
            .zip(self.receiver_bounds())
            .skip(2)
            .zip(self.leaf_positions(&elevator.def))
        {
            if let Some(id) = object {
                let _updated = scene.set_transform(*id, position, 0.0, 1.0);
                let _receiver = scene.set_lighting_receiver(*id, Some(self.probe), bounds);
                self.set_leaf_supports(scene, *id);
            }
        }
    }

    fn spawn_missing(&mut self, scene: &mut DynamicScene, def: &ElevatorDef) -> bool {
        let orientation = SpawnOrientation {
            base_rotation: Quat::from_rotation_y(def.rotation_degrees.to_radians()),
            spin_axis: [0.0, 1.0, 0.0],
        };
        let positions = self.positions(def);
        let receivers = self.receiver_bounds();
        let probe = self.probe;
        let mut spawned = false;
        for (index, (((id, registered), position), bounds)) in self
            .objects
            .iter_mut()
            .zip(self.meshes)
            .zip(positions)
            .zip(receivers)
            .enumerate()
        {
            if id.is_none()
                && let Some(mesh) = registered
                && let Some(new) = scene.spawn_registered(mesh, position, orientation, 0.0, 1.0)
            {
                let _set = scene.set_lighting_receiver(new, Some(probe), bounds);
                if index >= 2 {
                    let _supports = scene.set_lighting_supports(
                        new,
                        Some(
                            [probe;
                                crate::engine::lighting::entity_receivers::ENTITY_LIGHTING_ANCHORS],
                        ),
                    );
                }
                *id = Some(new);
                spawned = true;
            }
        }
        spawned
    }

    fn has_unspawned_parts(&self) -> bool {
        self.objects
            .iter()
            .zip(self.meshes)
            .any(|(id, mesh)| id.is_none() && mesh.is_some())
    }
}

fn register(scene: &mut DynamicScene, key: &str, model: &PropModel) -> Option<usize> {
    let alphas = model
        .submeshes
        .iter()
        .map(|part| part.alpha)
        .collect::<Vec<_>>();
    scene.register_model(key, model, model.textures.clone(), &alphas)
}

/// Models are installed with the level. Dynamic handles belong to the current
/// scene and are recreated only after an explicit scene wipe or lost capacity.
#[derive(Default)]
pub(in crate::engine::render) struct Draws {
    models: Vec<Option<Models>>,
    landings: Vec<LandingDraw>,
    initialized: bool,
    retry_revision: Option<u64>,
}

impl Draws {
    pub(in crate::engine::render) fn prepare(
        &mut self,
        catalog: &PropCatalog,
        assets: &mut PropAssets,
        level: &crate::engine::level::LevelDef,
        scene: Option<&TransportScene>,
    ) {
        self.clear_instances();
        self.models = level
            .elevators
            .iter()
            .map(|def| {
                Models::load(catalog, assets, def, scene)
                    .map_err(|error| {
                        crate::engine::logging::warn(format!("[elevators] {}: {error}", def.id));
                    })
                    .ok()
            })
            .collect();
    }

    pub(in crate::engine::render) fn clear_instances(&mut self) {
        self.landings.clear();
        self.initialized = false;
        self.retry_revision = None;
    }

    fn initialize(&mut self, scene: &mut DynamicScene, elevators: &[Elevator]) {
        for (lift, (elevator, prepared)) in elevators.iter().zip(&self.models).enumerate() {
            let Some(models) = prepared else {
                continue;
            };
            let leaf = register(scene, &format!("elevator:{lift}:leaf"), &models.leaf);
            let frames: Vec<_> = models
                .frames
                .iter()
                .enumerate()
                .map(|(index, (_, model))| {
                    register(scene, &format!("elevator:{lift}:frame:{index}"), model)
                })
                .collect();
            for (stop, landing, base) in fixed_landings(&elevator.def) {
                let Some(cabin_model) = models.cabins.get(stop).and_then(Option::as_ref) else {
                    continue;
                };
                let frame = models
                    .frame_slots
                    .get(stop)
                    .copied()
                    .flatten()
                    .and_then(|slot| frames.get(slot).copied().flatten());
                let cabin = register(scene, &format!("elevator:{lift}:cabin:{stop}"), cabin_model);
                let frame_bounds = frame
                    .and_then(|mesh| scene.meshes().get(mesh))
                    .map(|mesh| frame_receiver_bounds(mesh.bounds));
                let opening = elevator.landing_opening(stop);
                let light = cabin_light(&elevator.def, stop, landing.y, opening);
                self.landings.push(LandingDraw {
                    lift,
                    stop,
                    height: landing.y,
                    base: base.into(),
                    probe: landing_light_probe(&elevator.def, landing.y).into(),
                    frame_bounds,
                    opening,
                    meshes: [cabin, frame, leaf, leaf, leaf, leaf],
                    objects: [None; 6],
                    light: light.is_well_formed().then_some(light),
                });
            }
        }
        self.initialized = true;
    }

    pub(in crate::engine::render) fn sync(
        &mut self,
        scene: &mut DynamicScene,
        elevators: &[Elevator],
    ) -> bool {
        if elevators.len() != self.models.len() {
            return false;
        }
        let initialize = !self.initialized;
        if initialize {
            self.initialize(scene, elevators);
        }
        let try_spawn = initialize
            || self
                .retry_revision
                .is_some_and(|revision| revision != scene.revision());
        let mut spawned = false;
        for landing in &mut self.landings {
            let Some(elevator) = elevators.get(landing.lift) else {
                continue;
            };
            landing.sync_opening(scene, elevator);
            if try_spawn && landing.has_unspawned_parts() {
                spawned |= landing.spawn_missing(scene, &elevator.def);
            }
        }
        if try_spawn {
            self.retry_revision = self
                .landings
                .iter()
                .any(LandingDraw::has_unspawned_parts)
                .then(|| scene.revision());
        }
        spawned
    }

    pub(in crate::engine::render) fn lights(&self) -> impl Iterator<Item = &DynamicLight> {
        self.landings
            .iter()
            .filter_map(|landing| landing.light.as_ref())
    }
}

fn panel_symbol(label: &str, index: usize) -> u16 {
    if let Some(digit) = label.chars().find_map(|letter| letter.to_digit(10)) {
        return u16::try_from(digit).unwrap_or(0);
    }
    match label.chars().next().map(|c| c.to_ascii_uppercase()) {
        Some('G') => 10,
        Some('A') => 11,
        Some('B') => 12,
        Some('C') => 13,
        Some('D') => 14,
        _ => u16::try_from(index.saturating_add(1).min(9)).unwrap_or(1),
    }
}
fn number_uv(uv: &mut [f32; 2], glyph: u16) {
    let [u, v] = *uv;
    if (0.5..0.75).contains(&u) && (0.75..1.0).contains(&v) {
        let x = (u - 0.5) * 4.0;
        let y = (v - 0.75) * 4.0;
        *uv = [
            (f32::from(glyph % 4) + x).mul_add(0.0625, 0.5),
            (f32::from(glyph / 4) + y).mul_add(0.0625, 0.75),
        ];
    }
}
