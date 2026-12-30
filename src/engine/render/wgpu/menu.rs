//! A single menu texture, separate from the HUD image list and level assets.
//! The startup clear pass draws it before either UI presentation or readback.

use super::super::{surface, texture::SamplerPolicy};
use super::{DrawableSize, WgpuRenderer, startup::Backdrop};

const LABEL: Option<&str> = Some("places-menu-frame");

pub(super) struct Frame {
    texture: wgpu::Texture,
    sampler: wgpu::Sampler,
    crop: wgpu::Buffer,
    binding: wgpu::BindGroup,
    program: wgpu::RenderPipeline,
    format: wgpu::TextureFormat,
    drawable: Option<DrawableSize>,
    pending: bool,
}

impl WgpuRenderer {
    pub(crate) fn set_menu_frame(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), String> {
        let row = width.saturating_mul(4);
        if !(1..=1920).contains(&width)
            || !(1..=1080).contains(&height)
            || width.saturating_mul(9) != height.saturating_mul(16)
            || usize::try_from(row.saturating_mul(height)) != Ok(rgba.len())
        {
            return Err("Expected a 16:9 RGBA menu image up to 1920×1080".into());
        }
        if self.check_device_lost() {
            return Err("The graphics device is unavailable for the menu".into());
        }
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let frame = self
            .menu
            .get_or_insert_with(|| Frame::new(&self.device, self.config.format, size));
        frame.flush_skipped(&self.queue);
        if frame.texture.size() != size {
            frame.texture = texture(&self.device, size);
            frame.rebind(&self.device);
        }
        self.queue.write_texture(
            frame.texture.as_image_copy(),
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(height),
            },
            size,
        );
        frame.pending = true;
        Ok(())
    }

    pub(crate) fn clear_menu_frame(&mut self) {
        if self.backdrop == Some(Backdrop::Menu) {
            self.invalidate_frame();
            self.backdrop = Some(Backdrop::Clear);
        }
        if let Some(mut frame) = self.menu.take() {
            frame.flush_skipped(&self.queue);
        }
    }
}

impl Frame {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, size: wgpu::Extent3d) -> Self {
        let texture = texture(device, size);
        let sampler = device.create_sampler(&SamplerPolicy::ClampLinear.descriptor());
        let crop = device.create_buffer(&wgpu::BufferDescriptor {
            label: LABEL,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let program = pipeline(device, format);
        let binding = bind(device, &program, &texture, &sampler, &crop);
        Self {
            texture,
            sampler,
            crop,
            binding,
            program,
            format,
            drawable: None,
            pending: false,
        }
    }

    /// A skipped acquisition has no following draw submission. Flush before
    /// another upload so occlusion cannot accumulate staging allocations.
    fn flush_skipped(&mut self, queue: &wgpu::Queue) {
        if self.pending {
            let _submitted = queue.submit([]);
            self.pending = false;
        }
    }

    fn rebind(&mut self, device: &wgpu::Device) {
        self.binding = bind(
            device,
            &self.program,
            &self.texture,
            &self.sampler,
            &self.crop,
        );
    }

    pub(super) fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'_>,
        format: wgpu::TextureFormat,
        drawable: DrawableSize,
    ) {
        // Surface recovery may negotiate a different format after the image
        // was uploaded. Keep the texture and rebuild only the target state.
        if self.format != format {
            self.program = pipeline(device, format);
            self.format = format;
            self.rebind(device);
        }
        if self.drawable != Some(drawable) {
            let ratio = drawable.aspect_ratio() / (16.0 / 9.0);
            let scale = [ratio.min(1.0), ratio.recip().min(1.0), 0.0, 0.0];
            queue.write_buffer(&self.crop, 0, bytemuck::bytes_of(&scale));
            self.drawable = Some(drawable);
        }
        pass.set_pipeline(&self.program);
        pass.set_bind_group(0, &self.binding, &[]);
        pass.draw(0..3, 0..1);
        self.pending = false;
    }
}

fn texture(device: &wgpu::Device, size: wgpu::Extent3d) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: LABEL,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn bind(
    device: &wgpu::Device,
    program: &wgpu::RenderPipeline,
    texture: &wgpu::Texture,
    sampler: &wgpu::Sampler,
    crop: &wgpu::Buffer,
) -> wgpu::BindGroup {
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: LABEL,
        layout: &program.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: crop.as_entire_binding(),
            },
        ],
    })
}

fn pipeline(device: &wgpu::Device, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: LABEL,
        source: wgpu::ShaderSource::Wgsl(include_str!("menu.wgsl").into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: LABEL,
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("cover"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("poster"),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &surface::color_target_constants(format),
                ..wgpu::PipelineCompilationOptions::default()
            },
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}
