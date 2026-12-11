use super::{
    GpuTimer, SCENE_FORMAT, build_pass_pipeline, create_target_texture, encode_fullscreen,
};
use crate::engine::render::DrawableSize;
use wgpu::util::{DeviceExt, TextureDataOrder};

const AREA_PNG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/shared/render/smaa/area.png"
));
const SEARCH_PNG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/shared/render/smaa/search.png"
));

pub(super) fn lookup_bytes() -> u64 {
    // These embedded PNGs are always uploaded as single-level RGBA8.
    [AREA_PNG, SEARCH_PNG]
        .into_iter()
        .map(|png| {
            let width = png
                .get(16..20)
                .and_then(|bytes| bytes.try_into().ok())
                .map_or(u32::MAX, u32::from_be_bytes);
            let height = png
                .get(20..24)
                .and_then(|bytes| bytes.try_into().ok())
                .map_or(u32::MAX, u32::from_be_bytes);
            u64::from(width)
                .saturating_mul(u64::from(height))
                .saturating_mul(4)
        })
        .fold(0, u64::saturating_add)
}

pub(super) fn target_bytes(size: DrawableSize) -> u64 {
    super::target_bytes(size, EDGES).saturating_add(super::target_bytes(size, WEIGHTS))
}

const EDGES: wgpu::TextureFormat = wgpu::TextureFormat::Rg8Unorm;
const WEIGHTS: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

pub(super) struct Programs {
    edges: Program,
    weights: Program,
    blend: Program,
    area: wgpu::TextureView,
    search: wgpu::TextureView,
    zero_subsample: wgpu::Buffer,
}

struct Program {
    label: &'static str,
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

pub(super) struct Targets {
    edges: wgpu::TextureView,
    weights: wgpu::TextureView,
    edge_bind: wgpu::BindGroup,
    weight_bind: wgpu::BindGroup,
    blend_bind: wgpu::BindGroup,
}

impl Program {
    fn new(
        device: &wgpu::Device,
        label: &'static str,
        shader_source: &'static str,
        format: wgpu::TextureFormat,
        texture_count: u32,
        subsample: bool,
    ) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            ty,
            visibility: wgpu::ShaderStages::FRAGMENT,
            count: None,
        };
        let mut entries = vec![entry(
            0,
            wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        )];
        for binding in 1..=texture_count {
            entries.push(entry(
                binding,
                wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
            ));
        }
        if subsample {
            entries.push(entry(
                texture_count.saturating_add(1),
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(16),
                },
            ));
        }
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(label),
            entries: &entries,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(shader_source.into()),
        });
        let pipeline = build_pass_pipeline(device, label, &shader, &layout, "fragmentMain", format);
        Self {
            label,
            layout,
            pipeline,
        }
    }

    fn bind<'a>(
        &self,
        device: &wgpu::Device,
        resources: impl IntoIterator<Item = wgpu::BindingResource<'a>>,
    ) -> wgpu::BindGroup {
        let mut entries = Vec::new();
        for (binding, resource) in (0_u32..).zip(resources) {
            entries.push(wgpu::BindGroupEntry { binding, resource });
        }
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(self.label),
            layout: &self.layout,
            entries: &entries,
        })
    }
}

impl Programs {
    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Self, String> {
        let area = lookup(device, queue, "SMAA AreaTex", AREA_PNG)?;
        let search = lookup(device, queue, "SMAA SearchTex", SEARCH_PNG)?;
        Ok(Self {
            edges: Program::new(
                device,
                "places-smaa-edges",
                include_str!("smaa/edges-luma.wgsl"),
                EDGES,
                1,
                false,
            ),
            weights: Program::new(
                device,
                "places-smaa-weights",
                include_str!("smaa/weights.wgsl"),
                WEIGHTS,
                3,
                true,
            ),
            blend: Program::new(
                device,
                "places-smaa-blend",
                include_str!("smaa/blend.wgsl"),
                SCENE_FORMAT,
                2,
                false,
            ),
            area,
            search,
            zero_subsample: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("places-smaa-1x-subsample"),
                contents: bytemuck::bytes_of(&[0.0_f32; 4]),
                usage: wgpu::BufferUsages::UNIFORM,
            }),
        })
    }

    pub(super) fn targets(
        &self,
        device: &wgpu::Device,
        size: DrawableSize,
        scene: &wgpu::TextureView,
        nearest: &wgpu::Sampler,
        linear: &wgpu::Sampler,
    ) -> Targets {
        use wgpu::BindingResource::{Sampler, TextureView};
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let (_edge_texture, edges) =
            create_target_texture(device, self.edges.label, size, EDGES, usage);
        let (_weight_texture, weights) =
            create_target_texture(device, self.weights.label, size, WEIGHTS, usage);
        let edge_bind = self
            .edges
            .bind(device, [Sampler(nearest), TextureView(scene)]);
        let weight_bind = self.weights.bind(
            device,
            [
                Sampler(linear),
                TextureView(&edges),
                TextureView(&self.area),
                TextureView(&self.search),
                self.zero_subsample.as_entire_binding(),
            ],
        );
        let blend_bind = self.blend.bind(
            device,
            [Sampler(linear), TextureView(scene), TextureView(&weights)],
        );
        Targets {
            edges,
            weights,
            edge_bind,
            weight_bind,
            blend_bind,
        }
    }

    pub(super) fn encode(
        &self,
        targets: &Targets,
        encoder: &mut wgpu::CommandEncoder,
        output: &wgpu::TextureView,
        quad: &wgpu::Buffer,
        timer: Option<&GpuTimer>,
    ) {
        for (program, target, bind) in [
            (&self.edges, &targets.edges, &targets.edge_bind),
            (&self.weights, &targets.weights, &targets.weight_bind),
            (&self.blend, output, &targets.blend_bind),
        ] {
            encode_fullscreen(
                encoder,
                program.label,
                target,
                &program.pipeline,
                bind,
                quad,
                timer,
            );
        }
    }
}

fn lookup(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &'static str,
    bytes: &[u8],
) -> Result<wgpu::TextureView, String> {
    let image = crate::engine::materials::decode_png(bytes)?;
    let texture = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: image.width,
                height: image.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        TextureDataOrder::LayerMajor,
        &image.rgba,
    );
    Ok(texture.create_view(&wgpu::TextureViewDescriptor::default()))
}
