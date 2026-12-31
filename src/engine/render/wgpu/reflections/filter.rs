//! One render target per face, one reusable depth surface and one temporary
//! filtered chain. The persistent probes are only updated after filtering.

use wgpu::BindingResource::{Sampler, TextureView};
use wgpu::util::DeviceExt;

use super::super::{compute, gpu_timing::GpuTimer};
use super::{ProbeCube, REFLECTION_DEPTH_FORMAT, REFLECTION_FORMAT, ReflectionQuality};
use crate::engine::lighting::reflections::refresh::{Face, Schedule, taps};

const FILTER: &str = include_str!("../../../lighting/reflections/filter.wgsl");

pub(super) struct Filter {
    pub quality: ReflectionQuality,
    pub schedule: Schedule,
    pub faces: Vec<wgpu::TextureView>,
    pub depth: wgpu::TextureView,
    pipeline: wgpu::ComputePipeline,
    levels: Vec<Level>,
    source: wgpu::Texture,
    temporary: wgpu::Texture,
    blend: wgpu::Buffer,
}

struct Level {
    index: u32,
    edge: u32,
    bindings: Vec<wgpu::BindGroup>,
}

fn texture(
    device: &wgpu::Device,
    label: &'static str,
    edge: u32,
    levels: u32,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: edge,
            height: edge,
            depth_or_array_layers: 6,
        },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format: REFLECTION_FORMAT,
        usage,
        view_formats: &[],
    })
}

struct Inputs {
    source: wgpu::TextureView,
    sampler: wgpu::Sampler,
    previous: Vec<wgpu::TextureView>,
    blend: wgpu::Buffer,
}

impl Inputs {
    fn new(device: &wgpu::Device, source: &wgpu::Texture, cubes: &[ProbeCube]) -> Self {
        Self {
            source: source.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::Cube),
                ..Default::default()
            }),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("reflection-cone"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            previous: cubes
                .iter()
                .map(|cube| {
                    cube.texture().create_view(&wgpu::TextureViewDescriptor {
                        dimension: Some(wgpu::TextureViewDimension::D2Array),
                        ..Default::default()
                    })
                })
                .collect(),
            blend: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("reflection-history-weight"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        }
    }

    fn level(
        &self,
        device: &wgpu::Device,
        pipeline: &wgpu::ComputePipeline,
        temporary: &wgpu::Texture,
        index: u32,
        quality: ReflectionQuality,
    ) -> Level {
        let edge = temporary.width().checked_shr(index).unwrap_or(1).max(1);
        let constants = [
            index,
            temporary.mip_level_count(),
            taps(quality, index),
            edge,
        ];
        let mip = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("reflection-cone-parameters"),
            contents: bytemuck::bytes_of(&constants),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let output = temporary.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            base_mip_level: index,
            mip_level_count: Some(1),
            ..Default::default()
        });
        let bindings = self
            .previous
            .iter()
            .map(|previous| {
                compute::group(
                    device,
                    pipeline,
                    [
                        TextureView(&self.source),
                        Sampler(&self.sampler),
                        TextureView(previous),
                        TextureView(&output),
                        mip.as_entire_binding(),
                        self.blend.as_entire_binding(),
                    ],
                )
            })
            .collect();
        Level {
            index,
            edge,
            bindings,
        }
    }
}

impl Filter {
    pub fn new(
        device: &wgpu::Device,
        quality: ReflectionQuality,
        cubes: &[ProbeCube],
        cached: &std::sync::OnceLock<wgpu::ComputePipeline>,
    ) -> Option<Self> {
        let cube = cubes.first()?;
        let pipeline = cached
            .get_or_init(|| compute::pipeline(device, "reflection-filter", FILTER))
            .clone();
        let source = texture(
            device,
            "reflection-faces",
            cube.face_size,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST,
        );
        let temporary = texture(
            device,
            "reflection-filtered",
            cube.face_size,
            cube.mip_levels,
            wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
        );
        let faces = (0..6)
            .map(|layer| {
                source.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: layer,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let depth = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("reflection-face-depth"),
                size: wgpu::Extent3d {
                    width: cube.face_size,
                    height: cube.face_size,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                texture_binding_view_dimension: None,
                format: REFLECTION_DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        let inputs = Inputs::new(device, &source, cubes);
        let levels = (0..cube.mip_levels)
            .map(|index| inputs.level(device, &pipeline, &temporary, index, quality))
            .collect();
        Some(Self {
            quality,
            schedule: Schedule::default(),
            faces,
            depth,
            pipeline,
            levels,
            source,
            temporary,
            blend: inputs.blend,
        })
    }

    pub fn publish(
        &self,
        job: Face,
        cube: &ProbeCube,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        timer: &GpuTimer,
    ) {
        // All anchors share the raw target. Restore unaffected sides from
        // this anchor's sharp mip before the filter crosses face boundaries.
        for side in 0..6_u32 {
            if job.publish & (1 << side) != 0 {
                continue;
            }
            let mut sharp = cube.texture().as_image_copy();
            sharp.origin.z = side;
            let mut raw = self.source.as_image_copy();
            raw.origin.z = side;
            encoder.copy_texture_to_texture(
                sharp,
                raw,
                wgpu::Extent3d {
                    width: cube.face_size,
                    height: cube.face_size,
                    depth_or_array_layers: 1,
                },
            );
        }
        queue.write_buffer(
            &self.blend,
            0,
            bytemuck::bytes_of(&[job.history, 0.0, 0.0, 0.0]),
        );
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("reflection-filter"),
                timestamp_writes: timer.compute_writes("reflection-filter"),
            });
            pass.set_pipeline(&self.pipeline);
            for level in &self.levels {
                let Some(binding) = level.bindings.get(job.probe) else {
                    return;
                };
                pass.set_bind_group(0, binding, &[]);
                pass.dispatch_workgroups(level.edge.div_ceil(8), level.edge.div_ceil(8), 6);
            }
        }
        for level in &self.levels {
            let mut source = self.temporary.as_image_copy();
            source.mip_level = level.index;
            let mut destination = cube.texture().as_image_copy();
            destination.mip_level = level.index;
            encoder.copy_texture_to_texture(
                source,
                destination,
                wgpu::Extent3d {
                    width: level.edge,
                    height: level.edge,
                    depth_or_array_layers: 6,
                },
            );
        }
    }
}
