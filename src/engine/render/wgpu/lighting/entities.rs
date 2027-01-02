//! Gather the current world's diffuse field and dominant light once per actor.
//! The same receiver records bound the projected screen-space shadows.

mod proxy;
mod receivers;
mod rigid;

pub(in crate::engine::render::wgpu) use proxy::Proxy;
use receivers::{Blockers, Cell};
pub(in crate::engine::render::wgpu) use rigid::Rigid;

use super::super::{buffer_element_bytes, compute, gpu_timing::GpuTimer};
use super::probes::Motion;
use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::lighting::sources::{LightId, LiveLight, Spotlight};
use crate::engine::render::common::{
    character::{Character, MAX_CHARACTERS},
    dynamic::MAX_DYNAMIC_OBJECTS,
};
use crate::engine::spatial::Aabb;
use bytemuck::Zeroable;
use glam::{Mat4, Vec2, Vec3};

const COUNT: usize = MAX_CHARACTERS + MAX_DYNAMIC_OBJECTS;
// EntityLight in entity_light.wgsl has a span and three rows per RGB
// sample, with separate fields for the fused result and the cached light.
type EntityLight = [[f32; 4]; 1 + 3 * 3 + 3 * 4 + 2];
pub(in crate::engine::render::wgpu) const LIGHT_BYTES: u64 = buffer_element_bytes::<EntityLight>();
const SHAPES: usize =
    COUNT + MAX_CHARACTERS * proxy::PARTS * 2 + MAX_DYNAMIC_OBJECTS * rigid::PARTS;
pub(super) const SHAPE_BYTES: u64 = buffer_element_bytes::<[Shape; SHAPES]>();
const RECEIVER_BYTES: u64 = buffer_element_bytes::<[Receiver; COUNT]>();
pub(super) const INPUT_BYTES: u64 = RECEIVER_BYTES + SHAPE_BYTES;
pub(super) const OUTPUT_BYTES: u64 = buffer_element_bytes::<[EntityLight; COUNT]>();
pub(in crate::engine::render::wgpu) const STRIDE: u64 = buffer_element_bytes::<Shape>();

// Both the gather and projection mask this bit before indexing the light cache.
const REFRESH_LIGHT: u32 = 1 << 31;
const _: () = assert!(
    COUNT < 1 << 31,
    "receiver indices must fit below the refresh bit"
);

pub(in crate::engine::render::wgpu) fn character_slot(index: usize) -> u32 {
    u32::try_from(index.saturating_add(1)).unwrap_or_default()
}

pub(in crate::engine::render::wgpu) fn prop_slot(index: usize) -> u32 {
    character_slot(MAX_CHARACTERS.saturating_add(index))
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Receiver {
    centre: [f32; 3],
    index: u32,
    // Lowest and highest sample, footprint radius and actor opacity.
    span: [f32; 4],
    cell: Cell,
}

impl Receiver {
    fn same_anchors(&self, next: &Self) -> bool {
        self.index & !REFRESH_LIGHT == next.index
            && self.centre[0].to_bits() == next.centre[0].to_bits()
            && self.centre[2].to_bits() == next.centre[2].to_bits()
            && self.span[..2] == next.span[..2]
    }

    const fn set_refresh(&mut self, refresh: bool) -> bool {
        let previous = self.index;
        self.index &= !REFRESH_LIGHT;
        if refresh {
            self.index |= REFRESH_LIGHT;
        }
        previous != self.index
    }
}

pub(in crate::engine::render::wgpu) struct Subject<'a> {
    pub slot: u32,
    pub bounds: Aabb,
    pub opacity: f32,
    pub caster: Option<Caster<'a>>,
}

#[derive(Clone, Copy)]
pub(in crate::engine::render::wgpu) enum Caster<'a> {
    Character(&'a Proxy, &'a Character),
    Prop(&'a Rigid, Mat4),
}

#[derive(PartialEq)]
enum Pose {
    Character(u64, u64, Mat4),
    Prop(Rigid, Mat4),
}

#[derive(PartialEq)]
struct Key {
    slot: u32,
    bounds: Aabb,
    alpha: f32,
    pose: Option<Pose>,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Shape {
    a: [f32; 3],
    radius: f32,
    b: [f32; 3],
    index: u32,
    hull: [[f32; 3]; proxy::CORNERS],
    kind: u32,
    weight: f32,
    join: [f32; 4],
}

impl Shape {
    // Wire values match the shadow shader. Zero initializes a footprint.
    const BODY: u32 = 1;
    const SOLE: u32 = 2;
    const FOOT: u32 = 3;
    const RIGID: u32 = 4;
    const CYLINDER: u32 = 5;
    const ELLIPSOID: u32 = 6;

    fn sole(index: u32, a: Vec3, b: Vec3, radius: f32, weight: f32) -> Self {
        Self {
            a: a.to_array(),
            b: b.to_array(),
            index,
            radius,
            kind: Self::SOLE,
            weight,
            ..Self::zeroed()
        }
    }
}

struct Cached {
    key: Key,
    shapes: Vec<Shape>,
}

impl Subject<'_> {
    fn key(&self) -> Key {
        Key {
            slot: self.slot,
            bounds: self.bounds,
            alpha: self.opacity,
            pose: self.caster.map(|caster| match caster {
                Caster::Character(_, actor) => Pose::Character(
                    actor.blood_identity(),
                    actor.animator().revision(),
                    actor.transform(),
                ),
                Caster::Prop(proxy, model) => Pose::Prop(proxy.clone(), model),
            }),
        }
    }

    fn receiver(
        &self,
        surfaces: &LevelSurfaces<'_>,
        blockers: &Blockers,
        index: u32,
        shapes: &mut Vec<Shape>,
    ) -> Receiver {
        shapes.clear();
        let low = Vec3::from(self.bounds.min);
        let high = Vec3::from(self.bounds.max);
        let size = Vec3::new(high.x - low.x, high.y - low.y, high.z - low.z);
        let mid = low.midpoint(high);
        let half = (size.y * 0.42).max(0.001);
        let mut sample = Receiver {
            centre: mid.to_array(),
            index: self.slot.saturating_sub(1),
            span: [mid.y - half, mid.y + half, 0.0, 0.0],
            cell: Cell::zeroed(),
        };
        if self.opacity > 0.0
            && let Some(floor) = surfaces.floor_under(mid.x, mid.z, low.y + 0.08)
        {
            let lift = (low.y - floor).max(0.0);
            let radius = (size.x.min(size.z) * 0.62).clamp(0.055, 0.52);
            sample.centre[1] = floor;
            sample.span[2] = radius;
            sample.span[3] = self.opacity;
            sample.cell = blockers.cell(Vec2::new(mid.x, mid.z), floor, high.y);
            if sample.cell.reach > 0.01 && lift < 2.5 {
                match self.caster {
                    Some(Caster::Character(proxy, actor)) => {
                        proxy.pose(actor, surfaces, index, shapes);
                    }
                    Some(Caster::Prop(proxy, model)) => proxy.place(model, index, shapes),
                    None => {}
                }
                if !shapes.is_empty() {
                    sample.cell.detailed = if matches!(self.caster, Some(Caster::Prop(..))) {
                        2
                    } else {
                        1
                    };
                }
                shapes.push(Shape {
                    index,
                    weight: (1.0 - lift / (radius * 2.0).clamp(0.18, 0.85)).max(0.0),
                    ..Shape::zeroed()
                });
            }
        }
        sample
    }
}

pub(super) fn pipeline(device: &wgpu::Device) -> wgpu::ComputePipeline {
    compute::pipeline(
        device,
        "entity-probes",
        concat!(
            include_str!("lights.wgsl"),
            include_str!("../../../lighting/cabin.wgsl"),
            include_str!("emitter.wgsl"),
            include_str!("../../../lighting/probe_grid.wgsl"),
            include_str!("../../../lighting/entity_light.wgsl"),
            include_str!("../../../lighting/entity_probes.wgsl"),
        ),
    )
}

pub struct Entities {
    // These arrays belong to the installed level. Keep the last compact
    // draw order so a removal or slot reuse cannot inherit another contact.
    inputs: Vec<Cached>,
    blockers: Blockers,
    shapes: Vec<Shape>,
    vertices: wgpu::Buffer,
    contacts: wgpu::BindGroup,
    planes: u32,
    receivers: Vec<Receiver>,
    support: Option<([Vec3; 2], u32)>,
    light_changes: Motion,
    input: wgpu::Buffer,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
}

impl Entities {
    pub(super) fn new(
        device: &wgpu::Device,
        pipeline: &wgpu::ComputePipeline,
        bindings: &super::Bindings,
        membership: &wgpu::Buffer,
        level: &LevelDef,
    ) -> Self {
        let input = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("entity-receivers"),
            size: RECEIVER_BYTES,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let vertices = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("entity-shadow-shapes"),
            size: SHAPE_BYTES,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let contacts = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("entity-shadow-input"),
            layout: &super::super::screen::shadow_layout(device),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: input.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: bindings.entity_lobes.as_entire_binding(),
                },
            ],
        });
        let volume = &bindings.volume;
        let group = compute::group(
            device,
            pipeline,
            [
                volume.info.as_entire_binding(),
                wgpu::BindingResource::TextureView(&volume.pool),
                wgpu::BindingResource::Sampler(&volume.sampler),
                input.as_entire_binding(),
                bindings.entity_lobes.as_entire_binding(),
                bindings.lights.as_entire_binding(),
                membership.as_entire_binding(),
                wgpu::BindingResource::TextureView(&bindings.depth),
            ],
        );
        Self {
            inputs: Vec::new(),
            blockers: Blockers::new(level),
            shapes: Vec::new(),
            vertices,
            contacts,
            planes: 0,
            receivers: Vec::new(),
            support: None,
            light_changes: Motion::zeroed(),
            input,
            pipeline: pipeline.clone(),
            group,
        }
    }

    // Unlike the diffuse field, the source cache depends only on local light
    // reach and its atlas visibility. A moving lamp reports both footprints.
    pub(super) fn invalidate(&mut self, light: &LiveLight) {
        if light.id != LightId::Beam(Spotlight::Local)
            && light.active()
            && let Some(bounds) = light.reflection_bounds()
        {
            self.light_changes.invalidate(Some(bounds));
        }
    }

    pub fn prepare<'a>(
        &mut self,
        queue: &wgpu::Queue,
        level: &LevelDef,
        receivers: impl Iterator<Item = Subject<'a>>,
        solids: impl Iterator<Item = Aabb>,
        probes: &super::probes::Probes,
        published: bool,
    ) -> bool {
        let surfaces = LevelSurfaces::new(level);
        let blockers_changed = self.blockers.sync(solids);
        let mut count = 0_usize;
        let mut changed = false;
        let mut reshape = false;
        let mut relight = false;
        for input in receivers.filter(|input| !input.bounds.is_empty()) {
            let bounds = input.bounds;
            let key = input.key();
            let mut moved = false;
            if let Some((old, contact)) = self
                .inputs
                .get_mut(count)
                .zip(self.receivers.get_mut(count))
            {
                if blockers_changed || old.key != key {
                    let sample = input.receiver(
                        &surfaces,
                        &self.blockers,
                        u32::try_from(count).unwrap_or_default(),
                        &mut old.shapes,
                    );
                    moved = !contact.same_anchors(&sample);
                    old.key = key;
                    *contact = sample;
                    reshape = true;
                }
            } else {
                let mut shapes = Vec::new();
                let sample = input.receiver(
                    &surfaces,
                    &self.blockers,
                    u32::try_from(count).unwrap_or_default(),
                    &mut shapes,
                );
                self.inputs.push(Cached { key, shapes });
                self.receivers.push(sample);
                moved = true;
                reshape = true;
            }
            let refresh = moved
                || self.light_changes.affects(|region| {
                    Vec3::from(bounds.max).cmpge(region.min.into()).all()
                        && Vec3::from(bounds.min).cmple(region.max.into()).all()
                });
            if let Some(sample) = self.receivers.get_mut(count) {
                changed |= sample.set_refresh(refresh);
            }
            relight |= refresh;
            count = count.saturating_add(1);
        }
        self.light_changes = Motion::zeroed();
        reshape |= self.inputs.len() != count;
        self.inputs.truncate(count);
        self.receivers.truncate(count);
        if reshape {
            self.shapes.clear();
            self.planes = 1;
            for (entry, sample) in self.inputs.iter().zip(&self.receivers) {
                self.shapes.extend_from_slice(&entry.shapes);
                if sample.cell.detailed != 0 {
                    self.planes = self.planes.max(sample.cell.count.saturating_add(1));
                }
            }
            if !self.shapes.is_empty() {
                queue.write_buffer(&self.vertices, 0, bytemuck::cast_slice(&self.shapes));
            }
        }
        if count > 0 && (changed || reshape) {
            queue.write_buffer(&self.input, 0, bytemuck::cast_slice(&self.receivers));
        }
        // The fine/coarse blend can change as the camera moves even
        // without a scroll or publication. The level fixes the spacing.
        let support = (probes.field.support[0], probes.mode);
        let shifted = self.support.replace(support) != Some(support);
        count != 0 && (relight || published || shifted)
    }

    pub fn contacts(&self) -> super::super::screen::Contacts<'_> {
        super::super::screen::Contacts {
            vertices: &self.vertices,
            bindings: &self.contacts,
            instances: u32::try_from(self.shapes.len()).unwrap_or_default(),
            planes: self.planes,
        }
    }

    pub fn encode(&self, encoder: &mut wgpu::CommandEncoder, timer: &GpuTimer) {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("entity-probes"),
            timestamp_writes: timer.compute_writes("entity-probes"),
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.dispatch_workgroups(
            u32::try_from(self.receivers.len()).unwrap_or_default(),
            1,
            1,
        );
    }
}
