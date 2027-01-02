//! A single menu texture, separate from the HUD image list and level assets.
//! The startup clear pass draws it before either UI presentation or readback.

use super::super as gpu;
use super::device::Acquired;
use super::startup::Backdrop;
use super::{PendingFrame, WgpuRenderer};
use crate::engine::logging;
use crate::engine::render::cpu::Vertex;
use crate::engine::render::cpu::view::DrawableSize;
use gpu::postprocess::{PRESENTED_FORMAT, PostProcess};
use gpu::ui::UiRenderer;
use gpu::{surface, texture::SamplerPolicy};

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
        source: wgpu::ShaderSource::Wgsl(include_str!("../menu.wgsl").into()),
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

impl WgpuRenderer {
    /// Retains exactly the last presented game view, independently of world uploads.
    pub fn freeze_transition(&mut self) {
        self.release_receiver_history();
        self.finish_pending_resolve();
        if self.frozen_transition.is_none()
            && self.retiring_frozen_bytes == 0
            && let Some(post) = self.post.as_ref()
            && let Some(size) = post.presented_size()
        {
            let extra = gpu::postprocess::target_bytes(size, PRESENTED_FORMAT);
            let incoming = self.prepared_install.as_ref().map_or(0, |pending| {
                pending
                    .incoming_peak
                    .saturating_add(pending.auxiliary_texture_budget.resident)
            });
            if self
                .resident_world_charge()
                .saturating_add(incoming)
                .saturating_add(post.attachment_bytes())
                .saturating_add(self.retained_tool_depth_bytes())
                .saturating_add(extra)
                <= self.gpu_budget.limit
            {
                self.frozen_transition = post.freeze(&self.device, &self.queue);
            } else {
                logging::info(
                    "[map-budget] retaining the normal transition without an extra frozen-frame allocation",
                );
            }
        }
    }
    pub fn end_transition(&mut self) {
        if let Some(frame) = self.frozen_transition.take() {
            self.retiring_frozen_bytes = frame.bytes;
            drop(frame);
            self.fence_upload();
        }
    }
    #[must_use]
    pub const fn transition_frozen(&self) -> bool {
        self.frozen_transition.is_some()
    }

    pub(crate) fn render_backdrop(&mut self) {
        self.render_background(Backdrop::Clear);
    }

    pub(crate) fn render_menu_backdrop(&mut self) {
        self.render_background(Backdrop::Menu);
    }

    fn render_background(&mut self, source: Backdrop) {
        self.invalidate_frame();
        self.backdrop = Some(source);
        if self.check_device_lost() {
            return;
        }
        self.ensure_ready();
        if self.fatal.is_none() && !self.needs_configure && !self.drawable_size.is_empty() {
            self.render_startup_frame();
        }
    }

    pub fn set_ui_images(&mut self, images: Vec<crate::engine::render::UiImage>) {
        self.ui_images = images.into_iter().take(24).collect();
    }

    /// Selects editor artwork; the format-specific pipeline is rebuilt lazily.
    pub fn set_editor_ui(&mut self) {
        if !self.editor_ui {
            self.editor_ui = true;
            self.ui = None;
        }
    }

    /// Builds the UI pipeline and uploads its committed atlas once per format.
    pub(super) fn ensure_ui_pipeline(&mut self, format: wgpu::TextureFormat) {
        if self.ui.as_ref().map(UiRenderer::format) != Some(format) {
            let mut pipeline = crate::engine::perf::loading::StageTimer::new("renderer-pipelines");
            self.ui = Some(UiRenderer::new(
                &self.device,
                &self.queue,
                format,
                self.editor_ui,
            ));
            pipeline.step("ui-and-font-upload");
        }
        if let Some(ui) = self.ui.as_mut() {
            ui.set_images(&self.device, &self.queue, &self.ui_images);
        }
    }

    /// Draws the 2D UI vertex list into the frame acquired by `render_scene`.
    ///
    /// The 480x272 logical HUD, drawn after
    /// the scene resolve, with depth testing off and straight-alpha blending.
    /// The caller must run it between `render_scene` and `present`; with no
    /// acquired frame it is a no-op. Empty lists still finish the resolve.
    pub fn render_ui(&mut self, ui_vertices: &[Vertex]) {
        if self.check_device_lost() {
            return;
        }
        if self.fatal.is_some() || self.drawable_size.is_empty() {
            return;
        }
        // The capture replays the HUD when the direct fallback is active; the
        // post path's presented target already carries it.
        self.last_ui.clear();
        self.last_ui.extend_from_slice(ui_vertices);
        let presented_ready = self
            .post
            .as_ref()
            .and_then(PostProcess::presented_view)
            .is_some();
        if presented_ready && self.backdrop.is_none() {
            self.render_ui_into_presented(ui_vertices);
        } else if !ui_vertices.is_empty() {
            self.render_ui_into_surface(ui_vertices);
        }
    }

    /// The presented target's pixel size for the active level.
    ///
    /// The UI's viewport is computed against the presented target itself, so
    /// the HUD renders at drawable
    /// resolution even when the scene target is reduced under Low.
    pub(super) fn presented_drawable(&self) -> DrawableSize {
        self.post
            .as_ref()
            .and_then(PostProcess::presented_size)
            .unwrap_or(self.drawable_size)
    }

    pub(super) fn finish_pending_resolve(&mut self) {
        if self
            .pending_frame
            .as_ref()
            .is_some_and(|frame| frame.resolve.is_some())
        {
            self.render_ui_into_presented(&[]);
        }
    }

    /// A normal resolve and HUD share one pass. A restored frozen frame
    /// or an additional overlay must load its existing presented pixels.
    fn render_ui_into_presented(&mut self, ui_vertices: &[Vertex]) {
        if self.pending_frame.is_none() {
            return;
        }
        if !ui_vertices.is_empty() {
            self.ensure_ui_pipeline(PRESENTED_FORMAT);
            if self.fatal.is_some() {
                return;
            }
        }
        let drawable = self.presented_drawable();
        let (Some(post), Some(frame)) = (&self.post, &mut self.pending_frame) else {
            return;
        };
        let surface = frame
            .surface
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-wgpu-presented"),
            });
        let timer = Some(&self.gpu_timer);
        let overlay = self.ui.as_mut().filter(|_| !ui_vertices.is_empty());
        if let Some(path) = frame.resolve.take() {
            let Some(mut pass) = post.resolve_begin(&mut encoder, path, timer) else {
                return;
            };
            if let Some(ui) = overlay {
                let _stats = ui.draw(&self.device, &self.queue, &mut pass, drawable, ui_vertices);
            }
        } else if let Some(ui) = overlay
            && let Some(presented) = post.presented_view()
        {
            let _stats = ui.encode(
                &self.device,
                &self.queue,
                &mut encoder,
                (presented, drawable),
                ui_vertices,
                timer,
            );
        }
        post.encode_present_to(&mut encoder, &surface, Some(&self.gpu_timer));
        frame.submitted = self.queue.submit([encoder.finish()]);
        self.gpu_timer.finish_frame_submitted(&self.queue);
    }

    pub(super) fn render_transition_frame(&mut self) {
        self.ensure_ready();
        let offscreen = self.ensure_post_targets();
        if !offscreen && self.post.is_some() {
            return;
        }
        if self.fatal.is_some() || self.needs_configure || self.drawable_size.is_empty() {
            return;
        }
        self.gpu_timer.begin_frame(&self.queue);
        let frame = match self.acquire_frame() {
            Acquired::Frame(frame) => frame,
            Acquired::Skip => return,
        };
        self.pending_frame = Some(PendingFrame {
            surface: frame,
            resolve: None,
            submitted: None,
        });
        if let (Some(post), Some(frozen)) = (&self.post, &self.frozen_transition) {
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("places-frozen-transition"),
                });
            post.restore_frozen(&mut encoder, frozen);
            let _submission = self.queue.submit([encoder.finish()]);
        }
    }

    /// The direct fallback path's UI: no presented target exists, so the HUD
    /// blends straight into the sRGB surface.
    fn render_ui_into_surface(&mut self, ui_vertices: &[Vertex]) {
        self.ensure_ui_pipeline(self.config.format);
        if self.fatal.is_some() {
            return;
        }
        let Some(frame) = self.pending_frame.as_ref() else {
            return;
        };
        let Some(ui) = self.ui.as_mut() else {
            return;
        };
        let view = frame
            .surface
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let _draw_stats = ui.render(
            &self.device,
            &self.queue,
            &view,
            ui_vertices,
            self.drawable_size,
            Some(&mut self.gpu_timer),
        );
    }
}
