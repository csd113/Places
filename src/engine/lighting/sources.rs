//! World-space emitters. An aperture keeps its identity even when its
//! controller is off. The glowing material on the fixture is independent.

use glam::Vec3;

mod focus;
mod moving;
use focus::{Focus, Names};
pub use moving::{Attachment, Influence, Spotlight};
use moving::{Attachments, Mount};

use super::directional::DirectionalLight;
use super::light::compose_attached_yaw;
use super::math::EmitterYaw;
use super::{FixturePlacement, LightShape, LightSource, ceiling_height_factor, fixture_profile};
use crate::engine::level::{LevelDef, LevelSurfaces, LightMount};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum LightId {
    Fixture { index: usize, aperture: u8 },
    Prop { index: usize, source: usize },
    Attachment(u64),
    Beam(Spotlight),
    Global(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocalLight {
    pub source: LightSource,
    present: bool,
    /// World-space half axes. A point has two zero axes, a line has one.
    pub u: Vec3,
    pub v: Vec3,
    pub ceiling: bool,
    pub height_factor: f32,
    /// Local pigment excitation, independent of visible brightness.
    pub ultraviolet: f32,
    /// Downward extent of a ceiling pool, including lower storeys.
    pub drop_m: f32,
    /// Live tint and brightness applied to the neutral diffuser in the ray scene.
    pub aperture: [f32; 3],
}

impl LocalLight {
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite direction times a validated emitter length."
    )]
    fn axes(shape: LightShape, yaw: EmitterYaw) -> (Vec3, Vec3) {
        match shape {
            LightShape::Point => (Vec3::ZERO, Vec3::ZERO),
            LightShape::Rect {
                half_width,
                half_depth,
            } => {
                let (a, b) = yaw.footprint((half_width, half_depth)).half_axes();
                (Vec3::new(a.x, 0.0, a.y), Vec3::new(b.x, 0.0, b.y))
            }
            LightShape::Line { length } => (
                Vec3::from_array(yaw.line_direction()) * (0.5 * length),
                Vec3::ZERO,
            ),
        }
    }

    fn resolve(
        source: LightSource,
        yaw: EmitterYaw,
        ceiling: bool,
        placement: &FixturePlacement,
    ) -> Self {
        let (u, v) = Self::axes(source.shape, yaw);
        let center = Vec3::from_array(source.position);
        let height_factor = placement
            .room_index_at_height(center.x, center.y, center.z)
            .and_then(|index| placement.rooms().get(index))
            .map_or(1.0, |room| ceiling_height_factor(room.height_m));
        let drop_m = if ceiling {
            placement
                .rooms()
                .iter()
                .map(|room| center.y - room.floor_y + 1.0)
                .fold(source.range, f32::max)
        } else {
            0.0
        };
        Self {
            source,
            present: true,
            u,
            v,
            ceiling,
            height_factor,
            ultraviolet: 0.0,
            drop_m,
            aperture: [1.0; 3],
        }
    }

    // Compare the actual aperture axes. Authored yaw is already resolved
    // into them, and UV and caustic controls affect only direct shading.
    const fn diffuse_inputs(mut self) -> Self {
        self.source.rotation_degrees = 0.0;
        self.source.caustics = false;
        self.ultraviolet = 0.0;
        self
    }

    pub fn extent(self) -> f32 {
        (self.u.length_squared() + self.v.length_squared()).sqrt()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Emitter {
    Local(LocalLight),
    Attachment(Attachment),
    Spot(super::flashlight::Flashlight),
    Global(DirectionalLight),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveLight {
    pub id: LightId,
    pub emitter: Emitter,
    /// Controller ordinal in the entity simulation. Disabled individual
    /// prop bulbs remain disabled when their parent circuit is powered.
    controller: Option<usize>,
    owner: Option<usize>,
    focus: Focus,
}

impl LiveLight {
    /// The volume where changing this emitter can affect a captured view.
    /// A directional light has no finite extent.
    pub(in crate::engine) fn reflection_bounds(&self) -> Option<crate::engine::spatial::Aabb> {
        self.local_bounds()
            .or_else(|| self.influence().map(Influence::bounds))
    }

    pub fn owner_tag(self) -> u32 {
        self.owner
            .and_then(|owner| u32::try_from(owner).ok())
            .map_or(0, |n| n.saturating_add(1))
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Source extents use finite world-space vectors."
    )]
    pub(super) fn local_bounds(self) -> Option<crate::engine::spatial::Aabb> {
        let Emitter::Local(local) = self.emitter else {
            return None;
        };
        let center = Vec3::from_array(local.source.position);
        let radius = Vec3::splat(local.source.range + local.extent());
        Some(crate::engine::spatial::Aabb {
            min: (center - radius - Vec3::Y * local.drop_m).to_array(),
            max: (center + radius).to_array(),
        })
    }

    pub const fn ultraviolet(&self) -> f32 {
        match self.emitter {
            Emitter::Local(light) if light.present && light.source.enabled => light.ultraviolet,
            Emitter::Local(_) | Emitter::Attachment(_) | Emitter::Spot(_) | Emitter::Global(_) => {
                0.0
            }
        }
    }

    pub fn casts(&self) -> bool {
        self.active() || self.affects_water() || self.ultraviolet() > 0.0
    }

    pub fn active(&self) -> bool {
        match self.emitter {
            Emitter::Local(local) => local.present && local.source.is_active(),
            Emitter::Attachment(light) => light.intensity > 0.0,
            Emitter::Spot(beam) => beam.intensity > 0.0,
            Emitter::Global(sun) => sun.intensity > 0.0,
        }
    }
}

#[derive(Default)]
pub struct Sources {
    pub lights: Vec<LiveLight>,
    first_moving: usize,
    attachments: Attachments,
    mounts: std::collections::BTreeMap<usize, Mount>,
    names: Names,
}

impl Sources {
    pub fn resolve(level: &LevelDef, placement: &FixturePlacement) -> Self {
        let mut result = Self {
            names: Names::new(level),
            ..Self::default()
        };
        for (index, fixture) in level.ceiling_lights.iter().enumerate() {
            let profile = fixture_profile(&fixture.fixture);
            let center = [fixture.x, placement.fixture_y_for(fixture), fixture.z];
            let rotation = fixture.rotation_degrees;
            let source = LightSource {
                shape: profile.emission_shape(),
                position: profile.emission_position(center, rotation),
                rotation_degrees: rotation,
                color: fixture.emitted_color(),
                intensity: fixture.intensity(),
                range: fixture.range.unwrap_or_else(|| profile.default_range()),
                falloff: fixture.falloff.unwrap_or_default(),
                enabled: fixture.enabled,
                caustics: fixture.caustics(),
            }
            .sanitized();
            let ceiling = fixture.mount == LightMount::Ceiling;
            let yaw = if ceiling {
                EmitterYaw::fixture(rotation)
            } else {
                EmitterYaw::attached(rotation)
            };
            let mut push = |aperture, offset, power| {
                let mut strip = source;
                strip.position[1] += offset;
                strip.intensity *= power;
                result.lights.push(LiveLight {
                    id: LightId::Fixture { index, aperture },
                    emitter: Emitter::Local(LocalLight {
                        ultraviolet: fixture.ultraviolet * power,
                        aperture: fixture.face_radiance(),
                        ..LocalLight::resolve(strip, yaw, ceiling, placement)
                    }),
                    owner: Some(index),
                    focus: Focus {
                        enabled: source.enabled,
                        intensity: source.intensity,
                        color: source.color.to_array(),
                        share: if source.caustics { power } else { 0.0 },
                    },
                    controller: (fixture.switchable
                        || profile.kind == super::FixtureKind::BlacklightTube)
                        .then_some(index),
                });
            };
            if let Some(gap) = profile.paired_emitter_offset_y() {
                push(0, -gap, 0.5);
                push(1, gap, 0.5);
            } else {
                push(0, 0.0, 1.0);
            }
        }
        if level.props.iter().any(|prop| !prop.lights.is_empty()) {
            result.attach_props(level, placement);
        }
        result.first_moving = result.lights.len();
        for (index, definition) in level.global_illuminators.iter().enumerate() {
            if let Some(sun) = DirectionalLight::for_scene(definition) {
                result.lights.push(LiveLight {
                    id: LightId::Global(index),
                    focus: Focus {
                        enabled: definition.enabled,
                        intensity: definition.intensity,
                        color: definition.color,
                        share: f32::from(sun.caustics && sun.incoming[1] > 0.0),
                    },
                    emitter: Emitter::Global(sun),
                    controller: None,
                    owner: None,
                });
            }
        }
        result
    }

    fn attach_props(&mut self, level: &LevelDef, placement: &FixturePlacement) {
        let surfaces = LevelSurfaces::new(level);
        for (index, prop) in level
            .props
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.lights.is_empty())
        {
            let model = prop.placement_matrix(surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0));
            let control = prop.light_control();
            let _previous = self
                .mounts
                .insert(index, Mount::new(self.lights.len(), model, &prop.lights));
            for (ordinal, bulb) in prop.lights.iter().enumerate() {
                let position = model.transform_point3(Vec3::from_array(bulb.offset));
                let rotation = compose_attached_yaw(prop.rotation_degrees, bulb.rotation_degrees);
                let mut source = bulb
                    .to_source(position.to_array(), rotation, prop.scale)
                    .sanitized();
                let controlled = control.is_some_and(|state| state.switchable) && source.enabled;
                source.enabled &= control.is_none_or(|state| state.enabled);
                let local =
                    LocalLight::resolve(source, EmitterYaw::attached(rotation), false, placement);
                self.lights.push(LiveLight {
                    id: LightId::Prop {
                        index,
                        source: ordinal,
                    },
                    emitter: Emitter::Local(local),
                    focus: Focus {
                        enabled: source.enabled,
                        intensity: source.intensity,
                        color: source.color.to_array(),
                        share: f32::from(source.caustics),
                    },
                    owner: Some(level.ceiling_lights.len().saturating_add(index)),
                    controller: controlled
                        .then_some(level.ceiling_lights.len().saturating_add(index)),
                });
            }
        }
    }

    /// Replace only the installed local sources. The frame's attachments and
    /// global suffix keep their identities and their positions in the buffer.
    pub fn relight(
        &mut self,
        replacement: Self,
        mut changed: impl FnMut(&LiveLight),
    ) -> Result<bool, String> {
        let end = self.first_moving;
        if end != replacement.first_moving {
            return Err("Preview changed the number of local emitters".into());
        }
        let old = self
            .lights
            .get_mut(..end)
            .ok_or("Missing preview sources")?;
        let new = replacement
            .lights
            .get(..end)
            .ok_or("Missing edited sources")?;
        if !old
            .iter()
            .zip(new)
            .all(|(before, after)| before.id == after.id)
        {
            return Err("Preview changed the order of local emitters".into());
        }
        let mut edited = false;
        for (before, after) in old.iter_mut().zip(new) {
            if before != after {
                // Water controls and owner metadata do not illuminate probe hits.
                if let (Emitter::Local(previous), Emitter::Local(next)) =
                    (before.emitter, after.emitter)
                    && previous.diffuse_inputs() != next.diffuse_inputs()
                {
                    if before.active() {
                        changed(before);
                    }
                    if after.active()
                        && (!before.active() || before.local_bounds() != after.local_bounds())
                    {
                        changed(after);
                    }
                }
                *before = *after;
                edited = true;
            }
        }
        self.mounts = replacement.mounts;
        self.names = replacement.names;
        Ok(edited)
    }

    /// Fixture apertures and prop bulbs are contiguous in controller order.
    /// Report each powered footprint separately, including the one lost
    /// when a controller switches off.
    pub fn set_enabled(
        &mut self,
        controller: usize,
        enabled: bool,
        mut changed: impl FnMut(&LiveLight),
    ) -> bool {
        let Some(fixed) = self.lights.get_mut(..self.first_moving) else {
            return false;
        };
        let start = fixed.partition_point(|light| light.owner < Some(controller));
        let mut switched = false;
        for light in fixed.iter_mut().skip(start) {
            if light.owner != Some(controller) {
                break;
            }
            let before = *light;
            if light.controller == Some(controller)
                && let Emitter::Local(local) = &mut light.emitter
                && local.source.enabled != enabled
            {
                local.source.enabled = enabled;
                light.focus.enabled = enabled;
                let powered = if enabled { &*light } else { &before };
                if powered.active() {
                    changed(powered);
                }
                switched = true;
            }
        }
        switched
    }
}
