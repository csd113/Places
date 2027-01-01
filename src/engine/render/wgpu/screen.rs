//! Opaque receiver metadata and full-resolution screen-space light resolve.
//! Radiance uses the emission attachment before refraction and bloom need it.

use super::gpu_timing::GpuTimer;
use super::postprocess::SCENE_FORMAT;
use super::world::WorldFrame;
use crate::engine::lighting::screen::Budget;
use crate::engine::render::common::view::DrawableSize;

pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Uint;
const SOURCE: &str = concat!(
    include_str!("../../lighting/world_reflection_weight.wgsl"),
    include_str!("../../lighting/reflections/sampling.wgsl"),
    include_str!("../../lighting/entity_light.wgsl"),
    include_str!("../../lighting/screen.wgsl"),
    include_str!("../../lighting/entity_shadows.wgsl"),
);

pub const fn target(write_mask: wgpu::ColorWrites) -> wgpu::ColorTargetState {
    wgpu::ColorTargetState {
        format: FORMAT,
        blend: None,
        write_mask,
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct View {
    clip_from_world: [[f32; 4]; 4],
    world_from_clip: [[f32; 4]; 4],
    eye_scale: [f32; 4],
    anchors: [[f32; 4]; 2],
    budget: [u32; 4],
    reflection_fade: [f32; 4],
}

impl View {
    pub fn new(
        frame: &WorldFrame,
        anchors: [[f32; 4]; 2],
        height: u32,
        budget: Budget,
        diagnostic: u32,
    ) -> Self {
        let clip = frame.view_projection;
        let scale = 0.5
            * f32::from(u16::try_from(height).unwrap_or(u16::MAX))
            * clip.row(1).truncate().length();
        Self {
            clip_from_world: clip.to_cols_array_2d(),
            world_from_clip: clip.inverse().to_cols_array_2d(),
            eye_scale: frame.eye.extend(scale).to_array(),
            anchors,
            budget: [budget.ambient, budget.steps, diagnostic, budget.distance],
            reflection_fade: [
                budget.minimum_response,
                2.0 * budget.minimum_response,
                0.0,
                0.0,
            ],
        }
    }
}

pub const VIEW_BYTES: u64 = super::buffer_element_bytes::<View>();

fn layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let texture = |binding, sample_type| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("screen-input"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(VIEW_BYTES),
                },
                count: None,
            },
            texture(1, wgpu::TextureSampleType::Float { filterable: true }),
            texture(2, wgpu::TextureSampleType::Depth),
            texture(3, wgpu::TextureSampleType::Uint),
        ],
    })
}

pub(super) fn shadow_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("entity-shadow-input"),
        entries: &[0, 2].map(|binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }),
    })
}

pub struct Pipelines {
    compose: wgpu::RenderPipeline,
    contact: wgpu::RenderPipeline,
}

pub fn pipeline(device: &wgpu::Device) -> Pipelines {
    let label = Some("screen-lighting");
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label,
        source: wgpu::ShaderSource::Wgsl(SOURCE.into()),
    });
    let resources = |second: &wgpu::BindGroupLayout| {
        device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label,
            bind_group_layouts: &[Some(&layout(device)), Some(second)],
            immediate_size: 0,
        })
    };
    let instances = [Some(wgpu::VertexBufferLayout {
        array_stride: super::lighting::entities::STRIDE,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &wgpu::vertex_attr_array![
            0 => Float32x4, 1 => Float32x3, 2 => Uint32,
            3 => Float32x3, 4 => Float32x3, 5 => Float32x3, 6 => Float32x3,
            7 => Float32x3, 8 => Float32x3, 9 => Float32x3, 10 => Float32x3,
            11 => Float32x3, 12 => Float32x3, 13 => Uint32, 14 => Float32, 15 => Float32x4
        ],
    })];
    let create = |contact: bool| {
        let second = if contact {
            shadow_layout(device)
        } else {
            super::world::environment_bind_group_layout(device)
        };
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label,
            layout: Some(&resources(&second)),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some(if contact { "footprint" } else { "fullscreen" }),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: if contact { &instances } else { &[] },
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some(if contact { "contact_shadow" } else { "compose" }),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: SCENE_FORMAT,
                    // Union the blocked radiance in the cleared target, then
                    // subtract it once from the ordinary AO and specular resolve.
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::One,
                            operation: if contact {
                                wgpu::BlendOperation::Max
                            } else {
                                wgpu::BlendOperation::Subtract
                            },
                        },
                        alpha: wgpu::BlendComponent::REPLACE,
                    }),
                    write_mask: if contact {
                        wgpu::ColorWrites::COLOR
                    } else {
                        wgpu::ColorWrites::ALL
                    },
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    };
    Pipelines {
        compose: create(false),
        contact: create(true),
    }
}

pub struct Receivers {
    pub details: wgpu::TextureView,
    view: wgpu::Buffer,
    binding: wgpu::BindGroup,
}

impl Receivers {
    pub fn new(
        device: &wgpu::Device,
        size: DrawableSize,
        opaque: &wgpu::TextureView,
        depth: &wgpu::TextureView,
    ) -> Self {
        let (_, details) = super::postprocess::create_target_texture(
            device,
            "screen-receivers",
            size,
            FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let view = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("screen-camera"),
            size: VIEW_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("screen-inputs"),
            layout: &layout(device),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: view.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(opaque),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&details),
                },
            ],
        });
        Self {
            details,
            view,
            binding,
        }
    }

    pub fn compose(
        &self,
        pipeline: &Pipelines,
        output: &wgpu::TextureView,
        encoder: &mut wgpu::CommandEncoder,
        input: &Frame<'_>,
    ) {
        input
            .queue
            .write_buffer(&self.view, 0, bytemuck::bytes_of(&input.view));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("screen-lighting"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: output,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: input
                .timer
                .and_then(|timer| timer.pass_writes("screen-lighting")),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.binding, &[]);
        if let Some(batch) = &input.contacts
            && batch.instances > 0
            && input.view.budget[2] == 0
        {
            pass.set_pipeline(&pipeline.contact);
            pass.set_bind_group(1, batch.bindings, &[]);
            pass.set_vertex_buffer(0, batch.vertices.slice(..));
            pass.draw(0..6_u32.saturating_mul(batch.planes), 0..batch.instances);
        }
        pass.set_pipeline(&pipeline.compose);
        pass.set_bind_group(1, input.environment, &[]);
        pass.draw(0..3, 0..1);
    }
}

pub struct Contacts<'a> {
    pub vertices: &'a wgpu::Buffer,
    pub bindings: &'a wgpu::BindGroup,
    pub instances: u32,
    pub planes: u32,
}

pub struct Frame<'a> {
    pub contacts: Option<Contacts<'a>>,
    pub timer: Option<&'a GpuTimer>,
    pub queue: &'a wgpu::Queue,
    pub view: View,
    pub environment: &'a wgpu::BindGroup,
}
