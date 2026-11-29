//! Authored passenger-lift meshes. Gameplay remains the only transform owner.
use crate::engine::elevator::{
    CABIN_DOOR_Z, DOOR_BUTTON_GLYPH, Elevator, ElevatorDef, LANDING_DOOR_Z, MODEL_IDS, Phase, Stop,
    door_button_height, door_leaf_x,
};
use crate::engine::gltf::{PropModel, PropSubmesh, PropVertex};
pub use crate::engine::lighting::elevator::cabin_lights;
use crate::engine::loader::PropCatalog;
use crate::engine::materials::{MaterialAlpha, MaterialEmission, MaterialResponse};
use crate::engine::props::PropAssets;

/// Main rendered steel skin; collision intentionally retains wider stock.
/// The concealed centre seal projects to +.014 without covering the panel.
pub const LEAF_SURFACE_FRONT: f32 = -0.010;
pub const LEAF_SURFACE_BACK: f32 = 0.010;

#[derive(Clone, Copy)]
pub enum Part {
    Cabin(usize),
    Frame,
    Leaf,
}

/// Select the manufactured assembly's actual adjacent receiver, not a tint.
pub fn set_landing_receiver(
    scene: &mut super::dynamic::DynamicScene,
    id: super::dynamic::DynamicId,
    elevator: &Elevator,
    part: Part,
    position: [f32; 3],
) -> bool {
    let bounds = matches!(part, Part::Leaf).then(|| {
        crate::engine::lighting::elevator::leaf_receiver_bounds(
            LEAF_SURFACE_FRONT,
            LEAF_SURFACE_BACK,
        )
    });
    scene.set_lighting_receiver(
        id,
        Some(crate::engine::lighting::elevator::landing_light_probe(elevator, position).into()),
        bounds,
    )
}
pub struct Models {
    pub cabins: Vec<PropModel>,
    pub frame: PropModel,
    pub leaf: PropModel,
}
impl Models {
    #[must_use]
    pub fn model(&self, part: Part, _landing: usize) -> Option<&PropModel> {
        match part {
            Part::Cabin(index) => self.cabins.get(index),
            Part::Frame => Some(&self.frame),
            Part::Leaf => Some(&self.leaf),
        }
    }
}
/// Resolve through the normal bounded GLB cache; package identities cover all parts.
/// # Errors
/// Refuses missing/malformed assets or an inconsistent shared fitted atlas.
pub fn models(
    catalog: &PropCatalog,
    assets: &mut PropAssets,
    elevator: &ElevatorDef,
) -> Result<Models, String> {
    let mut resolved = Vec::new();
    for id in MODEL_IDS {
        let path = catalog
            .assets()
            .get(id)
            .and_then(|entry| entry.model.as_deref())
            .ok_or_else(|| format!("Elevator model {id} is absent from the catalog"))?;
        resolved.push(assets.resolve(path)?);
    }
    let cabin = resolved
        .first()
        .ok_or("Missing elevator cabin")?
        .model
        .clone();
    let frame = resolved
        .get(1)
        .ok_or("Missing elevator frame")?
        .model
        .clone();
    let leaf = resolved
        .get(2)
        .ok_or("Missing elevator leaf")?
        .model
        .clone();
    let button = &resolved.get(3).ok_or("Missing elevator button")?.model;
    Ok(Models {
        cabins: (0..elevator.stops.len())
            .map(|current| {
                attach_buttons(
                    cabin.clone(),
                    button,
                    &elevator.stops,
                    current,
                    elevator.disabled_basement,
                )
            })
            .collect::<Result<Vec<_>, _>>()?,
        frame,
        leaf,
    })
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
#[must_use]
pub fn parts(e: &Elevator) -> Vec<(Part, [f32; 3])> {
    let mut parts = Vec::new();
    let leaves = |y, z, progress: f32| {
        [
            (
                Part::Leaf,
                e.def.point(door_leaf_x(-1.0, progress), y, z).into(),
            ),
            (
                Part::Leaf,
                e.def.point(door_leaf_x(1.0, progress), y, z).into(),
            ),
        ]
    };
    for (i, stop) in e
        .def
        .stops
        .iter()
        .enumerate()
        .filter(|(_, s)| s.is_landing())
    {
        parts.push((Part::Cabin(i), e.def.point(0.0, stop.y, 0.0).into()));
        parts.push((Part::Frame, e.def.point(0.0, stop.y, 0.0).into()));
        let open = if i == e.at && e.phase != Phase::Moving {
            e.opening
        } else {
            0.0
        };
        parts.extend(leaves(stop.y, CABIN_DOOR_Z, open));
        parts.extend(leaves(stop.y, LANDING_DOOR_Z, open));
    }
    parts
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
