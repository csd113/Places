//! Bounded water presentation. Local impulses change normals only,
//! leaving collision and mean height intact.
use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec2, Vec3};
use wgpu::util::DeviceExt;

use crate::engine::level::{LevelDef, WaterVolumes};
use crate::engine::lighting::reflections::{NearestPlane, ReflectionRouting};
use crate::engine::render::common::dynamic::{DynamicId, WaterMotion};
use crate::engine::spatial::Aabb;

use super::refraction::{CopyRegion, PoolFootprint, Surface, planar_capture_region};
use crate::engine::render::DrawableSize;

pub const MAX_RIPPLES: usize = 8;
const LIFETIME: f32 = 2.8;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Ripple {
    pub origin_time: [f32; 4],
    pub shape: [f32; 4],
}

/// Shader-ready annulus bounds and decay, prepared once for each event/frame.
/// Logical event time/height remain in `Ripple`; the fragment only needs its
/// authored volume priority, horizontal origin, annulus and normal amplitude.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PreparedRipple {
    origin_bounds: [f32; 4],
    profile: [f32; 4],
}

impl Ripple {
    fn prepare(self, seconds: f32) -> PreparedRipple {
        let age = seconds - self.origin_time[3];
        if !(0.0..self.shape[2]).contains(&age) {
            return PreparedRipple::zeroed();
        }
        let front = age.mul_add(1.15, self.shape[1]);
        let width = age.mul_add(0.1, 0.14);
        let inner = (width.mul_add(-3.0, front) - 0.000_01).max(0.0);
        let outer = width.mul_add(3.0, front) + 0.000_01;
        let remaining = 1.0 - age / self.shape[2];
        PreparedRipple {
            origin_bounds: [
                self.origin_time[0],
                self.origin_time[2],
                inner * inner,
                outer * outer,
            ],
            profile: [
                self.shape[0] * remaining * remaining,
                front,
                width.recip(),
                self.shape[3],
            ],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Uniform {
    inverse: [[f32; 4]; 4],
    controls: [f32; 4],
    ripples: [PreparedRipple; MAX_RIPPLES],
}

#[derive(Default)]
struct Track {
    next: f32,
}

pub(super) struct WaterSurface {
    range: Option<usize>,
    surface: Surface,
}

#[derive(Default)]
pub struct Interactions {
    volumes: WaterVolumes,
    surfaces: Vec<WaterSurface>,
    visible_bounds: Option<Aabb>,
    pub(super) pool: PoolFootprint,
    tracks: HashMap<DynamicId, Track>,
    ripples: Vec<Ripple>,
    player: Option<Aabb>,
    player_next: f32,
    player_seconds: f32,
    emitted: u64,
    replaced: u64,
}

/// Prepare only actual tagged water triangles at upload, never per frame.
/// Any tagged corner conservatively retains the entire installed triangle.
pub(super) fn surface_bounds<'a>(
    vertices: &'a [super::world::WorldVertex],
    indices: &'a [u16],
    range: usize,
) -> impl Iterator<Item = WaterSurface> + 'a {
    indices
        .as_chunks::<3>()
        .0
        .iter()
        .filter_map(move |[a, b, c]| {
            let corners = [
                vertices.get(usize::from(*a))?,
                vertices.get(usize::from(*b))?,
                vertices.get(usize::from(*c))?,
            ];
            if !corners.iter().any(|vertex| vertex.water_surface > 0.5) {
                return None;
            }
            Some(WaterSurface {
                range: Some(range),
                surface: Surface::from_triangle(corners.map(|vertex| vertex.position)),
            })
        })
}

impl Interactions {
    pub fn install(&mut self, level: &LevelDef) {
        let volumes = WaterVolumes::from_level(level);
        let surfaces = volumes
            .volumes()
            .iter()
            .map(|volume| WaterSurface {
                range: None,
                surface: Surface::from_bounds(Aabb {
                    min: [volume.x0, volume.surface_y - 0.01, volume.z0],
                    max: [volume.x1, volume.surface_y + 0.01, volume.z1],
                }),
            })
            .collect();
        *self = Self {
            volumes,
            surfaces,
            ripples: Vec::with_capacity(MAX_RIPPLES),
            ..Self::default()
        };
    }

    /// Runtime installation replaces source fallback boxes with the actual
    /// tagged mesh footprint, retaining allocation across camera turns.
    pub(super) fn install_surfaces(&mut self, surfaces: Vec<WaterSurface>) {
        self.surfaces = surfaces;
        self.visible_bounds = None;
        self.pool = PoolFootprint::default();
    }

    pub(super) const fn has_surfaces(&self) -> bool {
        !self.surfaces.is_empty()
    }

    /// Every visible sheet receives water lighting and ripples. Only a
    /// member of an eligible draw may request a planar capture.
    pub(super) fn visible_water(
        &mut self,
        frame: &super::world::WorldFrame,
        routing: Option<&ReflectionRouting>,
        capture_size: DrawableSize,
    ) -> (bool, Option<usize>) {
        let mut nearest = NearestPlane::default();
        self.visible_bounds = None;
        self.pool = PoolFootprint::default();
        for member in &self.surfaces {
            let Some((bounds, clipped)) = member.surface.visible(frame) else {
                continue;
            };
            self.visible_bounds = Some(
                self.visible_bounds
                    .map_or(bounds, |other| other.union(&bounds)),
            );
            if let (Some(routes), Some(range)) = (routing, member.range)
                && let Some(index) = routes.plane_of_range(range)
                && let Some(plane) = routes.planes.get(index)
                && plane.pool
            {
                nearest.consider(index, plane, frame.eye.to_array(), bounds);
                // Include every potential pool consumer, even when several
                // heights compete for the one active reflection target.
                let matrix =
                    super::reflections::planar_view_projection(frame.view_projection, plane);
                self.pool
                    .include(matrix, capture_size, bounds, clipped.as_ref());
            }
        }
        (self.visible_bounds.is_some(), nearest.index())
    }

    pub(super) fn capture_region(
        &self,
        matrix: Mat4,
        size: DrawableSize,
        plane: &crate::engine::lighting::reflections::ReflectionPlane,
    ) -> CopyRegion {
        if plane.pool
            && let Some(region) = self.pool.bounds()
        {
            return region;
        }
        planar_capture_region(matrix, size, plane.bounds, plane.pool, None)
    }

    pub fn advance(
        &mut self,
        seconds: f32,
        delta: f32,
        motions: impl Iterator<Item = WaterMotion>,
    ) {
        self.ripples
            .retain(|ripple| seconds - ripple.origin_time[3] < LIFETIME);
        if self.volumes.is_empty() {
            return;
        }
        for motion in motions {
            let Some(current) = motion.current else {
                let _retired = self.tracks.remove(&motion.id);
                continue;
            };
            let next = self.tracks.get(&motion.id).map_or(0.0, |track| track.next);
            if seconds < next {
                continue;
            }
            if self.disturb(motion.previous, current, seconds, delta) {
                if self.tracks.len() >= super::super::common::dynamic::MAX_DYNAMIC_OBJECTS
                    && !self.tracks.contains_key(&motion.id)
                {
                    let oldest = self
                        .tracks
                        .iter()
                        .min_by(|(_, a), (_, b)| a.next.total_cmp(&b.next))
                        .map(|(id, _)| *id);
                    if let Some(id) = oldest {
                        let _retired = self.tracks.remove(&id);
                    }
                }
                self.tracks.entry(motion.id).or_default().next = seconds + 0.24;
            }
        }
    }

    pub fn player(&mut self, eye: Vec3, feet: f32, seconds: f32) {
        if self.volumes.is_empty() {
            return;
        }
        let current = Aabb {
            min: [eye.x - 0.2, feet, eye.z - 0.2],
            max: [eye.x + 0.2, eye.y + 0.1, eye.z + 0.2],
        };
        if let Some(previous) = self.player
            && seconds >= self.player_next
            && self.disturb(previous, current, seconds, seconds - self.player_seconds)
        {
            self.player_next = seconds + 0.26;
        }
        self.player = Some(current);
        self.player_seconds = seconds;
    }

    fn disturb(&mut self, previous: Aabb, current: Aabb, seconds: f32, delta_seconds: f32) -> bool {
        let centre =
            |bounds: Aabb| Vec3::from_array(bounds.min).midpoint(Vec3::from_array(bounds.max));
        let before = centre(previous);
        let after = centre(current);
        let delta = Vec3::new(after.x - before.x, after.y - before.y, after.z - before.z);
        // Teleports/loads are not impacts. Slow bobbing still emits a weak,
        // sparse wake; a truly settled body emits nothing.
        let travel = delta.length();
        if !(0.000_005..=3.0).contains(&travel) {
            return false;
        }
        let selected = self
            .volumes
            .volumes()
            .iter()
            .enumerate()
            .rev()
            .find(|(_, volume)| {
                volume.enabled
                    && volume.contains(after.x, after.z)
                    && current.min[1] <= volume.surface_y + 0.04
                    && current.max[1].max(previous.max[1]) >= volume.surface_y - 0.04
                    && previous.min[1].min(current.min[1]) <= volume.surface_y
            });
        let Some((volume_index, volume)) = selected else {
            return false;
        };
        let surface = volume.surface_y;
        let entry = previous.min[1] > surface && current.min[1] <= surface;
        let strength = if entry {
            ((delta.y.abs() / delta_seconds.clamp(0.001, 0.1)).mul_add(0.012, 0.025))
                .clamp(0.025, 0.1)
        } else {
            (travel / delta_seconds.clamp(0.001, 0.1) * 0.008).clamp(0.008, 0.035)
        };
        let radius = ((current.max[0] - current.min[0]).max(current.max[2] - current.min[2]) * 0.4)
            .clamp(0.08, 0.65);
        self.push(Ripple {
            origin_time: [after.x, surface, after.z, seconds],
            shape: [
                strength,
                radius,
                LIFETIME,
                f32::from(u16::try_from(volume_index.saturating_add(1)).unwrap_or(u16::MAX)),
            ],
        });
        true
    }

    fn push(&mut self, ripple: Ripple) {
        if self.ripples.len() == MAX_RIPPLES {
            // Preserve the strongest recent splashes while replacing the
            // oldest weak wake. All events have a hard lifetime regardless.
            let slot = self
                .ripples
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    (a.origin_time[3].mul_add(0.01, a.shape[0]))
                        .total_cmp(&(b.origin_time[3].mul_add(0.01, b.shape[0])))
                })
                .map(|(index, _)| index);
            if let Some(value) = slot.and_then(|index| self.ripples.get_mut(index)) {
                *value = ripple;
            }
            self.replaced = self.replaced.saturating_add(1);
        } else {
            self.ripples.push(ripple);
        }
        self.emitted = self.emitted.saturating_add(1);
    }

    pub fn uniform(&self, matrix: Mat4, seconds: f32, water: bool, glass_scale: Vec2) -> Uniform {
        let mut result = Uniform {
            inverse: if glass_scale == Vec2::ZERO {
                Mat4::IDENTITY
            } else {
                matrix.inverse()
            }
            .to_cols_array_2d(),
            controls: [
                glass_scale.x,
                f32::from(u8::from(water)),
                f32::from(u16::try_from(self.ripples.len()).unwrap_or(0)),
                glass_scale.y,
            ],
            ripples: [PreparedRipple::zeroed(); MAX_RIPPLES],
        };
        for (slot, event) in result.ripples.iter_mut().zip(&self.ripples) {
            *slot = event.prepare(seconds);
        }
        result
    }

    #[cfg(feature = "visual-diagnostics")]
    pub fn diagnostics(&self) -> serde_json::Value {
        serde_json::json!({"surface_bounds": self.surfaces.iter().take(64).map(|member| [member.surface.bounds.min, member.surface.bounds.max]).collect::<Vec<_>>(), "surface_count": self.surfaces.len(), "visible_bounds": self.visible_bounds.map(|bounds| [bounds.min, bounds.max]), "active":self.ripples.len(),"capacity":MAX_RIPPLES,"tracked":self.tracks.len(),"event_allocation":self.ripples.capacity(),"track_allocation":self.tracks.capacity(),"emitted":self.emitted,"replaced":self.replaced})
    }
}

pub fn uniform_buffer(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("places-water-controls"),
        contents: bytemuck::bytes_of(&Uniform::zeroed()),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    })
}
