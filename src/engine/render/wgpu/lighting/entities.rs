//! Gather the current world's directional diffuse coefficients once per actor.
//! The same compact upload supplies the screen pass with floor footprints.

use super::super::{buffer_element_bytes, compute, gpu_timing::GpuTimer};
use crate::engine::level::{LevelDef, LevelSurfaces, WallFrame};
use crate::engine::render::common::{character::MAX_CHARACTERS, dynamic::MAX_DYNAMIC_OBJECTS};
use crate::engine::spatial::Aabb;
use glam::{Vec2, Vec3};

const COUNT: usize = MAX_CHARACTERS + MAX_DYNAMIC_OBJECTS;
pub(super) const INPUT_BYTES: u64 = buffer_element_bytes::<[Receiver; COUNT]>();
pub(super) const OUTPUT_BYTES: u64 = buffer_element_bytes::<[[[f32; 4]; 10]; COUNT]>();
pub(in crate::engine::render::wgpu) const STRIDE: u64 = buffer_element_bytes::<Receiver>();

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
    // Lowest and highest sample, radius and opacity of the contact.
    span: [f32; 4],
}

// Limit the footprint to the near face, even if the other side of a thin
// wall has a coplanar floor. The depth and normal tests run at the pixel.
fn clearance(level: &LevelDef, at: Vec2, mut radius: f32) -> f32 {
    let walls = level.walls.iter().map(WallFrame::axis).chain(
        level
            .wall_segments
            .iter()
            .filter_map(crate::engine::level::WallSegmentDef::frame),
    );
    let squared = walls.fold(radius * radius, |distance, wall| {
        distance.min(wall.footprint().distance_squared(at))
    });
    radius = squared.sqrt();
    for pillar in &level.pillars {
        radius = radius.min(at.distance(Vec2::new(pillar.x, pillar.z)) - pillar.radius);
    }
    radius.max(0.0)
}

fn receiver(level: &LevelDef, slot: u32, bounds: Aabb, opacity: f32) -> Option<Receiver> {
    if bounds.is_empty() {
        return None;
    }
    let low = Vec3::from(bounds.min);
    let high = Vec3::from(bounds.max);
    let size = Vec3::new(high.x - low.x, high.y - low.y, high.z - low.z);
    let mid = low.midpoint(high);
    let half = (size.y * 0.42).max(0.001);
    let mut sample = Receiver {
        centre: mid.to_array(),
        index: slot.checked_sub(1)?,
        span: [mid.y - half, mid.y + half, 0.0, 0.0],
    };
    if opacity > 0.0
        && let Some(floor) = LevelSurfaces::new(level).floor_under(mid.x, mid.z, low.y + 0.08)
    {
        let lift = (low.y - floor).max(0.0);
        let radius = (size.x.min(size.z) * 0.75).clamp(0.055, 0.55);
        let weight = (1.0 - lift / (radius * 1.6).clamp(0.18, 0.75)).max(0.0);
        if weight > 0.0 {
            sample.centre[1] = floor;
            sample.span[2] = clearance(
                level,
                Vec2::new(mid.x, mid.z),
                radius * 0.3_f32.mul_add(-weight, 1.3),
            );
            sample.span[3] = 0.38 * weight * weight * opacity;
        }
    }
    Some(sample)
}

pub(super) fn pipeline(device: &wgpu::Device) -> wgpu::ComputePipeline {
    compute::pipeline(
        device,
        "entity-probes",
        concat!(
            include_str!("../../../lighting/probe_grid.wgsl"),
            include_str!("../../../lighting/entity_probes.wgsl"),
        ),
    )
}

pub struct Entities {
    // These arrays belong to the installed level. Keep the last compact
    // draw order so a removal or slot reuse cannot inherit another contact.
    inputs: Vec<(u32, Aabb, f32)>,
    receivers: Vec<Receiver>,
    support: Option<([Vec3; 2], u32)>,
    input: wgpu::Buffer,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
}

impl Entities {
    pub(super) fn new(
        device: &wgpu::Device,
        pipeline: &wgpu::ComputePipeline,
        bindings: &super::Bindings,
    ) -> Self {
        let input = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("entity-receivers"),
            size: INPUT_BYTES,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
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
            ],
        );
        Self {
            inputs: Vec::new(),
            receivers: Vec::new(),
            support: None,
            input,
            pipeline: pipeline.clone(),
            group,
        }
    }

    pub fn prepare(
        &mut self,
        queue: &wgpu::Queue,
        level: &LevelDef,
        receivers: impl Iterator<Item = (u32, Aabb, f32)>,
        probes: &super::probes::Probes,
        published: bool,
    ) -> bool {
        let mut count = 0;
        let mut changed = false;
        for input @ (slot, bounds, alpha) in receivers {
            if self.inputs.get(count) != Some(&input) {
                let Some(sample) = receiver(level, slot, bounds, alpha) else {
                    continue;
                };
                if let Some((old, contact)) = self
                    .inputs
                    .get_mut(count)
                    .zip(self.receivers.get_mut(count))
                {
                    *old = input;
                    *contact = sample;
                } else {
                    self.inputs.push(input);
                    self.receivers.push(sample);
                }
                changed = true;
            }
            count = count.saturating_add(1);
        }
        self.inputs.truncate(count);
        self.receivers.truncate(count);
        if changed {
            queue.write_buffer(&self.input, 0, bytemuck::cast_slice(&self.receivers));
        }
        // The fine/coarse blend can change as the camera moves even
        // without a scroll or publication. The level fixes the spacing.
        let support = (probes.field.support[0], probes.mode);
        let shifted = self.support.replace(support) != Some(support);
        count != 0 && (changed || published || shifted)
    }

    pub fn contacts(&self) -> (&wgpu::Buffer, u32) {
        (
            &self.input,
            u32::try_from(self.receivers.len()).unwrap_or_default(),
        )
    }

    pub fn encode(&self, encoder: &mut wgpu::CommandEncoder, timer: &GpuTimer) {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("entity-probes"),
            timestamp_writes: timer.compute_writes("entity-probes"),
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.dispatch_workgroups(self.contacts().1, 1, 1);
    }
}
