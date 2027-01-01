//! Host and WGSL records shared by raster and probe-hit shading.
use bytemuck::{Pod, Zeroable};
use glam::Vec3;

use super::super::buffer_element_bytes;
use crate::engine::lighting::LightFalloff;
use crate::engine::lighting::shadows::{Resident, SUN_DEPTH, SUN_EXTENT, sun_frame};
use crate::engine::lighting::sources::{Attachment, Emitter, LightId, LiveLight, Spotlight};

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(super) struct Header {
    pub grid: [u32; 4],
    pub counts: [u32; 4],
    pub cabin: Cabin,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(super) struct Cabin {
    bounds: [f32; 4],
    portal: [f32; 4],
    doors: [f32; 4],
}

impl Header {
    pub(super) fn sync_sources(&mut self, sources: &super::Sources) -> Result<bool, String> {
        let count = u32::try_from(sources.lights.len()).map_err(|e| e.to_string())?;
        let locals = u32::try_from(sources.local_count()).map_err(|e| e.to_string())?;
        if self.counts[0] == locals && self.counts[1] == count {
            return Ok(false);
        }
        self.grid[3] = locals.div_ceil(32);
        self.counts[0] = locals;
        self.counts[1] = count;
        Ok(true)
    }
}

impl Cabin {
    pub(crate) const fn profile() -> Self {
        use crate::engine::elevator::{
            CABIN_DOOR_Z, DEPTH, DOOR_HEIGHT, HEIGHT, LANDING_DOOR_Z, WIDTH,
        };
        use crate::engine::render::common::elevators::{LEAF_SURFACE_BACK, LEAF_SURFACE_FRONT};
        let jamb = crate::engine::lighting::elevator::JAMB_CLEAR_HALF_WIDTH;
        Self {
            bounds: [WIDTH * 0.5, HEIGHT, DEPTH, 0.360],
            portal: [jamb, 0.012, DOOR_HEIGHT, jamb],
            doors: [
                CABIN_DOOR_Z + LEAF_SURFACE_BACK,
                CABIN_DOOR_Z + LEAF_SURFACE_FRONT,
                LANDING_DOOR_Z + LEAF_SURFACE_BACK,
                LANDING_DOOR_Z + LEAF_SURFACE_FRONT,
            ],
        }
    }
}
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(super) struct Light {
    position_range: [f32; 4],
    radiance_extent: [f32; 4],
    axis_u: [f32; 4],
    axis_v: [f32; 4],
    direction_far: [f32; 4],
    flags: [u32; 4],
    focus: [f32; 4],
}

pub(super) const LIGHT_BYTES: u64 = buffer_element_bytes::<Light>();
pub(super) const HEADER: u64 = buffer_element_bytes::<Header>();
pub const MIN_BYTES: u64 = HEADER + LIGHT_BYTES;

/// Exact inputs to the local influence bounds in both cluster shaders.
#[derive(PartialEq)]
pub(super) struct Bounds {
    position_range: [f32; 4],
    extent: f32,
    drop_m: f32,
}

impl Light {
    const fn bounds(&self) -> Bounds {
        Bounds {
            position_range: self.position_range,
            extent: self.radiance_extent[3],
            drop_m: if self.flags[2] & 255 == 1 {
                self.axis_v[3]
            } else {
                0.0
            },
        }
    }

    pub(super) fn screen_bounds(&self) -> Option<Bounds> {
        (self.flags[3] != 0
            || self.focus[3] != 0.0
            || (self.flags[2] & 255 < 2 && self.axis_u[3] > 0.0))
            .then(|| self.bounds())
    }

    pub(super) fn probe_bounds(&self) -> Option<Bounds> {
        (self.flags[3] != 0).then(|| self.bounds())
    }

    // Only local apertures and unenclosed point sources participate in
    // receiver shadow history. Colour, power and focus don't change its
    // depth test. Include the atlas assignment and pending faces in flags.
    pub(super) fn same_shadow(&self, other: &Self) -> bool {
        self.flags == other.flags
            && self.bounds() == other.bounds()
            && self.axis_u[..3] == other.axis_u[..3]
            && self.axis_v[..3] == other.axis_v[..3]
            && self.direction_far[3].to_bits() == other.direction_far[3].to_bits()
    }

    fn attachment(source: Attachment, layer: u32, edge: u32) -> Self {
        let mut record = Self {
            position_range: source.position.extend(source.radius).to_array(),
            radiance_extent: Vec3::from_array(source.color.map(|c| c * source.intensity))
                .extend(0.035)
                .to_array(),
            direction_far: [0.0, 0.0, 0.0, source.radius],
            flags: [layer, edge, 3, u32::from(source.intensity > 0.0)],
            ..Self::zeroed()
        };
        if let Some(cabin) = source.enclosure {
            let (sin, cos) = cabin.rotation_degrees.to_radians().sin_cos();
            record.axis_u = cabin.origin.extend(cabin.half_gap).to_array();
            record.axis_v = [cos, -sin, f32::from(cabin.landing_doors), 0.0];
            record.flags[2] = 4;
        }
        record
    }

    pub(super) fn pack(input: LiveLight, resident: Option<Resident>) -> Self {
        let layer = resident.map_or(0, |entry| entry.layer.saturating_add(1));
        let edge = resident.map_or(1, |entry| entry.projection.edge);
        let strength = match input.emitter {
            Emitter::Local(local) => {
                crate::engine::lighting::LOCAL_LIGHT_STRENGTH * local.height_factor
            }
            Emitter::Attachment(_) | Emitter::Spot(_) | Emitter::Global(_) => 1.0,
        };
        let [r, g, b] = input.focus_radiance().map(|v| v * strength);
        let focus = [r, g, b, f32::from(input.affects_water())];
        let mut record = match input.emitter {
            Emitter::Local(local) => {
                let source = local.source;
                let rgb = if input.active() {
                    source
                        .color
                        .to_array()
                        .map(|channel| channel * strength * source.intensity)
                } else {
                    [0.0; 3]
                };
                let falloff = match source.falloff {
                    LightFalloff::Smooth => 0,
                    LightFalloff::Linear => 1,
                    LightFalloff::Constant => 2,
                };
                Self {
                    focus,
                    position_range: Vec3::from_array(source.position)
                        .extend(source.range)
                        .to_array(),
                    radiance_extent: Vec3::from_array(rgb).extend(local.extent()).to_array(),
                    axis_u: local.u.extend(input.ultraviolet()).to_array(),
                    axis_v: local.v.extend(local.drop_m).to_array(),
                    // A local light has two frame axes, leaving the direction
                    // vector for the current radiance of its visible face.
                    direction_far: Vec3::from_array(local.aperture)
                        .extend(source.range + local.extent() + local.drop_m)
                        .to_array(),
                    flags: [
                        layer,
                        edge,
                        u32::from(local.ceiling) | (falloff << 8_u32),
                        if input.active() {
                            1 | (input.owner_tag() << 2_u32)
                        } else {
                            0
                        },
                    ],
                }
            }
            Emitter::Attachment(source) => Self::attachment(source, layer, edge),
            Emitter::Spot(beam) => {
                let kind = if input.id == LightId::Beam(Spotlight::Local) {
                    5
                } else {
                    6
                };
                // Clip correction changes only the depth row.
                let matrix = resident
                    .and_then(|entry| entry.projection.spot)
                    .unwrap_or_else(|| beam.projection());
                Self {
                    focus,
                    position_range: beam.position.extend(beam.range).to_array(),
                    radiance_extent: Vec3::from_array(beam.color.map(|c| c * beam.intensity))
                        .extend(0.01)
                        .to_array(),
                    axis_u: matrix.row(0).truncate().extend(beam.outer_cos).to_array(),
                    axis_v: matrix.row(1).truncate().extend(beam.inner_cos).to_array(),
                    direction_far: beam.direction.extend(beam.range).to_array(),
                    flags: [layer, edge, kind, u32::from(input.active())],
                }
            }
            Emitter::Global(sun) => {
                let incoming = Vec3::from_array(sun.incoming);
                let center = resident.map_or(Vec3::ZERO, |record| record.projection.origin);
                let (origin, right, vertical) = sun_frame(incoming, center, edge);
                let rgb = sun.color.map(|channel| channel * sun.intensity);
                Self {
                    focus,
                    position_range: origin.extend(SUN_EXTENT).to_array(),
                    radiance_extent: Vec3::from_array(rgb).extend(sun.angular_radius).to_array(),
                    axis_u: right.extend(0.0).to_array(),
                    axis_v: vertical.extend(0.0).to_array(),
                    direction_far: incoming.extend(SUN_DEPTH).to_array(),
                    flags: [layer, edge, 2, if sun.cast_shadows { 1 } else { 2 }],
                }
            }
        };
        // Low bytes are emitter kind and falloff. The next six bits
        // invalidate individual cube faces without losing clean neighbours.
        record.flags[2] |= resident.map_or(0, |entry| u32::from(entry.pending) << 16_u32);
        record
    }
}
