//! Assemble the world shader and create and select the raster variants for each pass.

use super::super as gpu;
use super::bindings::world_camera_bind_group_layout;
use super::{WorldPipeline, dynamic_lights_bind_group_layout, world_vertex_layout};
use crate::engine::render::cpu::materials::BatchPass;
use glam::Mat4;
use gpu::surface::DEPTH_FORMAT;

/// The assembled world shader, including lighting-owned surface optics.
pub const WORLD_SHADER_SRC: &str = concat!(
    include_str!("../storm.wgsl"),
    "\n",
    include_str!("../posed_visibility_layout.wgsl"),
    include_str!("../../../lighting/tracing.wgsl"),
    include_str!("../../../lighting/posed_traversal.wgsl"),
    include_str!("../../../lighting/tracing_scene.wgsl"),
    include_str!("../attached_lights.wgsl"),
    include_str!("../../../lighting/attached_light_visibility.wgsl"),
    include_str!("../../../lighting/flashlight_visibility.wgsl"),
    include_str!("../../../lighting/flashlight_caster.wgsl"),
    include_str!("../../../lighting/cabin.wgsl"),
    "\n",
    include_str!("../../../lighting/entity_light.wgsl"),
    include_str!("../world.wgsl"),
    include_str!("../lighting/lights.wgsl"),
    include_str!("../lighting/emitter.wgsl"),
    include_str!("../lighting/shadow_blockers.wgsl"),
    include_str!("../lighting/shadow_memo.wgsl"),
    include_str!("../lighting/direct.wgsl"),
    include_str!("../../../lighting/probe_grid.wgsl"),
    include_str!("../lighting/indirect.wgsl"),
    include_str!("../../../lighting/probe_sampling.wgsl"),
    include_str!("../../../lighting/world_diffuse.wgsl"),
    include_str!("../world_material.wgsl"),
    include_str!("../../../lighting/world_reflection_weight.wgsl"),
    include_str!("../../../lighting/reflections/sampling.wgsl"),
    include_str!("../world_reflection_capture.wgsl"),
    include_str!("../../../lighting/world_emission.wgsl"),
    include_str!("../world_shaded.wgsl"),
    include_str!("../../../lighting/world_ultraviolet.wgsl"),
    include_str!("../world_fragment.wgsl"),
    include_str!("../atmosphere.wgsl"),
    "\n",
    include_str!("../caustics.wgsl"),
    include_str!("../../../lighting/caustics.wgsl"),
    include_str!("../water_surface_nodes.wgsl"),
    include_str!("../refraction.wgsl"),
    include_str!("../water.wgsl"),
    "\n",
    include_str!("../../../lighting/water_optics.wgsl")
);

// Group declarations are validated against device limits even if an entry point
// is unused. Five-group devices must never receive the instance shader module.
fn world_shader_source(instanced: bool) -> std::borrow::Cow<'static, str> {
    #[cfg(feature = "visual-diagnostics")]
    let mut source = gpu::diagnostics::world_shader_source(WORLD_SHADER_SRC);
    #[cfg(not(feature = "visual-diagnostics"))]
    let mut source: std::borrow::Cow<'static, str> = WORLD_SHADER_SRC.into();
    if instanced {
        source
            .to_mut()
            .push_str(include_str!("../prop_instances.wgsl"));
    }
    source
}

/// Name of the world vertex entry point.
const WORLD_VERTEX_ENTRY: &str = "vs_main";
/// Name of the opaque and translucent world fragment entry point for the sRGB
/// surface (the direct path).
const WORLD_FRAGMENT_ENTRY: &str = "fs_main";
/// Name of the alpha-tested world fragment entry point for the sRGB surface.
const WORLD_CUTOUT_FRAGMENT_ENTRY: &str = "fs_cutout";
/// Name of the opaque and translucent entry point for a raw (non-sRGB) scene or
/// reflection target, which writes linear HDR values.
const WORLD_FRAGMENT_ENTRY_RAW: &str = "fs_main_raw";
/// Name of the alpha-tested entry point for a raw target.
const WORLD_CUTOUT_FRAGMENT_ENTRY_RAW: &str = "fs_cutout_raw";
/// Name of the emissive-pass opaque fragment entry point.
const WORLD_EMISSION_FRAGMENT_ENTRY: &str = "fs_emission";
/// Name of the emissive-pass alpha-tested fragment entry point.
const WORLD_EMISSION_CUTOUT_FRAGMENT_ENTRY: &str = "fs_emission_cutout";

/// Entity raster policy; unknown transforms stay conservatively two-sided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntityCullMode {
    TwoSided,
    Regular,
    Reflected,
}

const fn entity_cull_mode(
    pass: BatchPass,
    double_sided: bool,
    reflected: Option<bool>,
) -> EntityCullMode {
    match (pass, double_sided, reflected) {
        (BatchPass::Opaque, false, Some(false)) => EntityCullMode::Regular,
        (BatchPass::Opaque, false, Some(true)) => EntityCullMode::Reflected,
        _ => EntityCullMode::TwoSided,
    }
}

/// Transform parity used by entity pipelines. Singular or invalid matrices
/// cannot establish a front side and retain the two-sided fallback.
pub(in crate::engine::render::wgpu) fn culling_reflected(model: Mat4) -> Option<bool> {
    let determinant = model.determinant();
    (model.is_finite() && determinant.is_finite() && determinant.abs() > 1.0e-8)
        .then_some(determinant < 0.0)
}

/// Model materials cannot receive the editor-only ceiling-cutaway flag.
#[derive(Clone, Copy)]
enum WorldShaderKind {
    Architecture,
    Model,
    ResolvedModel,
    LocalAtlas,
    LocalBlend,
}

impl WorldShaderKind {
    const fn resolved(self) -> bool {
        matches!(self, Self::LocalAtlas | Self::ResolvedModel)
    }
}

/// One world pipeline variant's distinguishing state.
///
/// The six material passes share the shader module, vertex layout, depth
/// format, winding and bind group layouts; only these fields differ.
#[derive(Clone, Copy)]
enum WorldVertexKind {
    Standard,
    CharacterBlend,
}

#[derive(Clone, Copy)]
struct WorldPipelineVariant {
    label: &'static str,
    fragment_entry: &'static str,
    /// The same pass's entry point for a raw (non-sRGB) target.
    fragment_entry_raw: &'static str,
    blend: Option<wgpu::BlendState>,
    depth_write: bool,
    cull: Option<wgpu::Face>,
    instanced: bool,
    vertex_kind: WorldVertexKind,
    rigid: bool,
    shader_kind: WorldShaderKind,
}

/// The reference's translucent blend state, exactly.
///
/// The OpenGL reference calls `glBlendFunc(SRC_ALPHA, ONE_MINUS_SRC_ALPHA)`
/// once, which applies the same factors and `FUNC_ADD` to both the colour and
/// the alpha channel. wgpu's convenience `BlendState::ALPHA_BLENDING` uses
/// `ONE`/`ONE_MINUS_SRC_ALPHA` for the alpha channel instead, so the state is
/// written out explicitly rather than approximated.
const TRANSLUCENT_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::SrcAlpha,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::SrcAlpha,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
};

/// Six material-pass pipeline variants. Opaque scene and emission variants
/// share the requested sidedness. Cutout and blend retain their two-sided
/// coverage contract; callers select culled opaque variants per entity primitive.
/// Architectural and static-prop ranges use the two-sided set.
///
/// The emissive variants mirror the reference's `u_emission_only` path: the
/// same material states, the emissive term alone, written with depth writes off
/// into the raw bloom source. The cut-out variant keeps the reference's
/// `discard`.
#[must_use]
const fn world_pipeline_variants(cull_opaque: bool) -> [WorldPipelineVariant; 6] {
    [
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-opaque",
            fragment_entry: WORLD_FRAGMENT_ENTRY,
            fragment_entry_raw: WORLD_FRAGMENT_ENTRY_RAW,
            blend: None,
            depth_write: true,
            cull: if cull_opaque {
                Some(wgpu::Face::Back)
            } else {
                None
            },
        },
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-cutout",
            fragment_entry: WORLD_CUTOUT_FRAGMENT_ENTRY,
            fragment_entry_raw: WORLD_CUTOUT_FRAGMENT_ENTRY_RAW,
            blend: None,
            depth_write: true,
            cull: None,
        },
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-translucent",
            fragment_entry: WORLD_FRAGMENT_ENTRY,
            fragment_entry_raw: WORLD_FRAGMENT_ENTRY_RAW,
            blend: Some(TRANSLUCENT_BLEND),
            depth_write: false,
            cull: None,
        },
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-emission",
            fragment_entry: WORLD_EMISSION_FRAGMENT_ENTRY,
            fragment_entry_raw: WORLD_EMISSION_FRAGMENT_ENTRY,
            blend: None,
            depth_write: false,
            cull: if cull_opaque {
                Some(wgpu::Face::Back)
            } else {
                None
            },
        },
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-emission-blend",
            fragment_entry: "fs_emission_blend",
            fragment_entry_raw: "fs_emission_blend",
            blend: Some(TRANSLUCENT_BLEND),
            depth_write: false,
            cull: None,
        },
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-emission-cutout",
            fragment_entry: WORLD_EMISSION_CUTOUT_FRAGMENT_ENTRY,
            fragment_entry_raw: WORLD_EMISSION_CUTOUT_FRAGMENT_ENTRY,
            blend: None,
            depth_write: false,
            cull: None,
        },
    ]
}

fn build_character_blend_pipelines(
    device: &wgpu::Device,
    layouts: [&wgpu::BindGroupLayout; 4],
    state: (wgpu::TextureFormat, wgpu::FrontFace, bool),
) -> Option<[wgpu::RenderPipeline; 2]> {
    let (format, front, raw) = state;
    if format == DEPTH_FORMAT {
        return None;
    }
    let extra = gpu::character::blend::layout(device);
    let [camera, texture, material, lights] = layouts;
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("places-character-blend-pipeline-layout"),
        bind_group_layouts: &[
            Some(camera),
            Some(texture),
            Some(material),
            Some(&extra),
            Some(lights),
        ],
        immediate_size: 0,
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("places-character-blend-shader"),
        source: wgpu::ShaderSource::Wgsl(gpu::character::blend::shader_source()?.into()),
    });
    let [_, _, scene, _, emission, _] = world_pipeline_variants(false);
    Some([scene, emission].map(|mut variant| {
        variant.vertex_kind = WorldVertexKind::CharacterBlend;
        variant.shader_kind = WorldShaderKind::Model;
        build_world_pipeline(
            device,
            &layout,
            &shader,
            (format, front, raw),
            front,
            variant,
        )
    }))
}

/// Builds one world pipeline variant from the shared pipeline layout, shader
/// and target format.
pub(in crate::engine::render::wgpu) fn specialized_instances() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("PLACES_BENCH").as_deref() != Ok("1")
            || std::env::var("PLACES_BENCH_INSTANCE_KIND").as_deref() != Ok("0")
    })
}

fn world_fragment_constants(
    format: wgpu::TextureFormat,
    variant: WorldPipelineVariant,
    capture: bool,
) -> [(&'static str, f64); 9] {
    let [display] = gpu::surface::color_target_constants(format);
    let architectural = matches!(variant.shader_kind, WorldShaderKind::Architecture);
    let atlas = matches!(
        variant.shader_kind,
        WorldShaderKind::LocalAtlas | WorldShaderKind::LocalBlend
    );
    let resolved = variant.shader_kind.resolved();
    // Opaque, cutout and shadow programs have no scene-read optics.
    let blend = variant.blend.is_some() && format != DEPTH_FORMAT;
    [
        display,
        ("editor_ceiling_gate", f64::from(u8::from(architectural))),
        ("resolved_indirect", f64::from(u8::from(resolved))),
        ("local_atlas", f64::from(u8::from(atlas))),
        ("reflection_capture", f64::from(u8::from(capture))),
        ("water_blend_pass", f64::from(u8::from(blend))),
        (
            "ribbed_glass_displacement_pixels",
            if blend
                && (architectural || matches!(variant.shader_kind, WorldShaderKind::LocalBlend))
            {
                f64::from(gpu::refraction::GLASS_DISPLACEMENT)
            } else {
                0.0_f64
            },
        ),
        (
            "legacy_glass_frost_radius_pixels",
            f64::from(gpu::refraction::LEGACY_GLASS_FROST_RADIUS),
        ),
        (
            "max_glass_frost_radius_pixels",
            f64::from(gpu::refraction::MAX_GLASS_FROST_RADIUS),
        ),
    ]
}

fn world_fragment_entry(
    format: wgpu::TextureFormat,
    front_face: wgpu::FrontFace,
    raw_target: bool,
    variant: WorldPipelineVariant,
) -> (Option<&'static str>, bool, bool) {
    let shadow = format == DEPTH_FORMAT;
    // Only the main opaque pass produces screen-space inputs. Reflected
    // projections reverse winding, and transparent draws use forward shading.
    let receiver = format == gpu::postprocess::SCENE_FORMAT
        && raw_target
        && front_face == wgpu::FrontFace::Ccw
        && variant.depth_write;
    let beam = format == wgpu::TextureFormat::Rgba32Uint;
    let fragment_entry = if receiver || beam {
        match (beam, variant.fragment_entry == WORLD_CUTOUT_FRAGMENT_ENTRY) {
            (true, true) => "fs_probe_cutout",
            (true, false) if variant.depth_write && front_face == wgpu::FrontFace::Ccw => {
                "fs_probe_main"
            }
            (true, false) => "fs_probe",
            (false, true) => "fs_receiver_cutout",
            (false, false) => "fs_receiver",
        }
    } else if shadow {
        if variant.blend.is_some() {
            "fs_shadow_blend"
        } else if variant.fragment_entry.contains("cutout") {
            "fs_shadow_cutout"
        } else {
            // The only per-instance opacity is checked on the CPU.
            return (None, false, false);
        }
    } else if raw_target && front_face == wgpu::FrontFace::Cw && variant.depth_write {
        if variant.fragment_entry == WORLD_CUTOUT_FRAGMENT_ENTRY {
            "fs_reflection_cutout"
        } else {
            "fs_reflection"
        }
    } else if raw_target {
        variant.fragment_entry_raw
    } else {
        variant.fragment_entry
    };
    (Some(fragment_entry), receiver, beam)
}

fn build_world_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    target: (wgpu::TextureFormat, wgpu::FrontFace, bool),
    front_face: wgpu::FrontFace,
    variant: WorldPipelineVariant,
) -> wgpu::RenderPipeline {
    // Mirroring a model changes raster winding without changing the view,
    // its clipping plane or its output attachments.
    let (format, view_face, raw_target) = target;
    let shadow = format == DEPTH_FORMAT;
    let (fragment_entry, receiver, beam) =
        world_fragment_entry(format, view_face, raw_target, variant);
    let color = Some(wgpu::ColorTargetState {
        format,
        blend: if beam { None } else { variant.blend },
        write_mask: wgpu::ColorWrites::ALL,
    });
    let targets: &[Option<wgpu::ColorTargetState>] = if shadow {
        &[]
    } else if beam {
        &[color.clone(), color]
    } else if receiver {
        &[color, Some(gpu::screen::target(wgpu::ColorWrites::ALL))]
    } else {
        &[color]
    };
    // Use the view winding here. A mirrored instance can reverse its own
    // winding without changing whether this target is a reflection.
    let capture = raw_target && view_face == wgpu::FrontFace::Cw;
    let fragment_constants = world_fragment_constants(format, variant, capture);
    let instance_constants: [(&str, f64); 1] = [(
        "prop_kind",
        if specialized_instances() {
            if variant.rigid { 2.0 } else { 1.0 }
        } else {
            0.0
        },
    )];
    let vertex_layouts = [Some(world_vertex_layout())];
    let blend_layouts = [
        Some(world_vertex_layout()),
        Some(gpu::character::blend::vertex_layout()),
    ];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(variant.label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(if variant.instanced {
                "vs_prop_instance"
            } else {
                WORLD_VERTEX_ENTRY
            }),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: if variant.instanced {
                    &instance_constants
                } else {
                    &[]
                },
                ..Default::default()
            },
            buffers: match variant.vertex_kind {
                WorldVertexKind::Standard => &vertex_layouts,
                WorldVertexKind::CharacterBlend => &blend_layouts,
            },
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            // Places winding: the front side is the side the geometric normal
            // points to (right-hand rule over p0 -> p1 -> p2), and WebGPU's
            // `Ccw` is the right-handed convention. The planar capture reverses
            // it, exactly like the reference's `glFrontFace(GL_CW)`.
            front_face,
            cull_mode: variant.cull,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(world_depth_state(shadow, capture, variant)),
        multisample: wgpu::MultisampleState::default(),
        fragment: fragment_entry.map(|entry| wgpu::FragmentState {
            module: shader,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &fragment_constants,
                ..Default::default()
            },
            targets,
        }),
        multiview_mask: None,
        cache: None,
    })
}

const fn world_depth_state(
    shadow: bool,
    capture: bool,
    variant: WorldPipelineVariant,
) -> wgpu::DepthStencilState {
    // The receiver pass already clipped the reflected view. With invariant
    // positions, equal depth selects its surviving surface before shading.
    let clipped = capture && variant.depth_write && variant.shader_kind.resolved();
    wgpu::DepthStencilState {
        format: DEPTH_FORMAT,
        depth_write_enabled: Some(shadow || (variant.depth_write && !clipped)),
        depth_compare: Some(if clipped {
            wgpu::CompareFunction::Equal
        } else {
            wgpu::CompareFunction::LessEqual
        }),
        stencil: wgpu::StencilState::default(),
        bias: if shadow {
            wgpu::DepthBiasState {
                constant: 2,
                // Projected receiver depths handle the filter radius.
                // Cover just the one-texel bilinear comparison footprint.
                slope_scale: 1.0,
                clamp: 0.0,
            }
        } else {
            wgpu::DepthBiasState::default()
        },
    }
}

fn build_world_variants(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    state: (wgpu::TextureFormat, wgpu::FrontFace, bool, bool),
) -> [wgpu::RenderPipeline; 6] {
    let (format, front_face, raw_target, cull_opaque) = state;
    let [
        opaque_variant,
        cutout_variant,
        translucent_variant,
        emission_variant,
        emission_blend_variant,
        emission_cutout_variant,
    ] = world_pipeline_variants(cull_opaque);
    let build = |variant| {
        build_world_pipeline(
            device,
            layout,
            shader,
            (format, front_face, raw_target),
            front_face,
            variant,
        )
    };
    let opaque = build(opaque_variant);
    let cutout = build(cutout_variant);
    let translucent = build(translucent_variant);
    let (emission, emission_cutout, emission_blend) = if format == DEPTH_FORMAT {
        (opaque.clone(), cutout.clone(), translucent.clone())
    } else {
        (
            build(emission_variant),
            build(emission_cutout_variant),
            build(emission_blend_variant),
        )
    };
    [
        opaque,
        cutout,
        translucent,
        emission,
        emission_blend,
        emission_cutout,
    ]
}

struct InstancePipelines {
    passes: [wgpu::RenderPipeline; 6],
    entities: [wgpu::RenderPipeline; 4],
    rigid: TwoSidedPipelines,
}

fn build_prop_pipelines(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layouts: [&wgpu::BindGroupLayout; 5],
    state: (wgpu::TextureFormat, wgpu::FrontFace, bool),
) -> InstancePipelines {
    let [
        bind_group_layout,
        texture_layout,
        material_layout,
        environment_layout,
        lights_layout,
    ] = layouts;
    let (format, front_face, raw_target) = state;
    let instance_layout = gpu::prop_instances::layout(device);
    let instance_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("places-shared-props-pipeline-layout"),
        bind_group_layouts: &[
            Some(bind_group_layout),
            Some(texture_layout),
            Some(material_layout),
            Some(environment_layout),
            Some(lights_layout),
            Some(&instance_layout),
        ],
        immediate_size: 0,
    });
    let passes = world_pipeline_variants(false).map(|mut variant| {
        variant.instanced = true;
        // Alpha-tested/blended programs already need their coverage branches;
        // keep their established shader to avoid redundant specialization.
        if variant.blend.is_none() && !variant.fragment_entry.contains("cutout") {
            variant.shader_kind = WorldShaderKind::Model;
        }
        build_world_pipeline(
            device,
            &instance_pipeline_layout,
            shader,
            state,
            front_face,
            variant,
        )
    });
    let entities = build_entity_pipelines(
        device,
        &instance_pipeline_layout,
        shader,
        format,
        (front_face, raw_target, true),
    );
    let rigid = build_two_sided_pipelines(
        device,
        &instance_pipeline_layout,
        shader,
        format,
        (front_face, raw_target),
        true,
    );
    InstancePipelines {
        passes,
        entities,
        rigid,
    }
}

/// Opaque scene/emission pipelines with matching ordinary and reflected facing.
fn build_entity_pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    state: (wgpu::FrontFace, bool, bool),
) -> [wgpu::RenderPipeline; 4] {
    let (front, raw, instanced) = state;
    let [mut opaque, _, _, mut emission, _, _] = world_pipeline_variants(true);
    opaque.instanced = instanced;
    opaque.rigid = instanced;
    opaque.shader_kind = WorldShaderKind::Model;
    emission.instanced = instanced;
    emission.rigid = instanced;
    emission.shader_kind = WorldShaderKind::Model;
    let reflected = match front {
        wgpu::FrontFace::Ccw => wgpu::FrontFace::Cw,
        wgpu::FrontFace::Cw => wgpu::FrontFace::Ccw,
    };
    let build = |face, variant| {
        build_world_pipeline(device, layout, shader, (format, front, raw), face, variant)
    };
    if format == DEPTH_FORMAT {
        let regular = build(front, opaque);
        let mirrored = build(reflected, opaque);
        return [regular.clone(), regular, mirrored.clone(), mirrored];
    }
    [
        build(front, opaque),
        build(front, emission),
        build(reflected, opaque),
        build(reflected, emission),
    ]
}

struct TwoSidedPipelines {
    opaque: wgpu::RenderPipeline,
    resolved: Option<wgpu::RenderPipeline>,
    emission: wgpu::RenderPipeline,
}

pub(super) struct ModelPipelines {
    two_sided: TwoSidedPipelines,
    local_atlas: Option<wgpu::RenderPipeline>,
    local_blend: Option<wgpu::RenderPipeline>,
    pub(super) water_sheet: Option<wgpu::RenderPipeline>,
    opaque_culled: wgpu::RenderPipeline,
    emission_culled: wgpu::RenderPipeline,
    opaque_culled_reflected: wgpu::RenderPipeline,
    emission_culled_reflected: wgpu::RenderPipeline,
}

/// Two-sided opaque model programs retain all authored faces and material work,
/// while architecture alone keeps the editor ceiling-cutaway discard.
fn build_two_sided_pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    state: (wgpu::FrontFace, bool),
    rigid: bool,
) -> TwoSidedPipelines {
    let [mut opaque, _, _, mut emission, _, _] = world_pipeline_variants(false);
    opaque.instanced = rigid;
    opaque.rigid = rigid;
    emission.instanced = rigid;
    emission.rigid = rigid;
    opaque.shader_kind = WorldShaderKind::Model;
    emission.shader_kind = WorldShaderKind::Model;
    let build = |variant| {
        build_world_pipeline(
            device,
            layout,
            shader,
            (format, state.0, state.1),
            state.0,
            variant,
        )
    };
    let scene = build(opaque);
    let bloom = if format == DEPTH_FORMAT {
        scene.clone()
    } else {
        build(emission)
    };
    // Gameplay geometry and two-sided models share this program. On
    // Apple GPUs the unused forward sampler spills registers even when
    // every pixel has a prepass answer. Reflections also bind their own
    // full-size answers. Keep the generic program for unbound targets.
    let scene_target = format == gpu::postprocess::SCENE_FORMAT && state.1;
    let resolved = (scene_target && gpu::lighting::receivers::metal_tuning(device)).then(|| {
        build(WorldPipelineVariant {
            shader_kind: WorldShaderKind::ResolvedModel,
            label: "places-wgpu-world-resolved",
            ..opaque
        })
    });
    TwoSidedPipelines {
        opaque: scene,
        resolved,
        emission: bloom,
    }
}

fn build_model_pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    state: (wgpu::FrontFace, bool),
) -> ModelPipelines {
    let two_sided = build_two_sided_pipelines(device, layout, shader, format, state, false);
    let [opaque, _, blend, _, _, _] = world_pipeline_variants(false);
    let build = |variant| {
        build_world_pipeline(
            device,
            layout,
            shader,
            (format, state.0, state.1),
            state.0,
            variant,
        )
    };
    let [
        opaque_culled,
        emission_culled,
        opaque_culled_reflected,
        emission_culled_reflected,
    ] = build_entity_pipelines(device, layout, shader, format, (state.0, state.1, false));
    let scene_target = format == gpu::postprocess::SCENE_FORMAT && state.1;
    let main = scene_target && state.0 == wgpu::FrontFace::Ccw;
    let local_atlas = scene_target.then(|| {
        build(WorldPipelineVariant {
            shader_kind: WorldShaderKind::LocalAtlas,
            label: "places-wgpu-world-local-atlas",
            ..opaque
        })
    });
    // Only the last translucent layer owns the prepass answer. Specialize
    // direct lighting independently so other layers retain forward diffuse.
    let local_blend = main.then(|| {
        build(WorldPipelineVariant {
            shader_kind: WorldShaderKind::LocalBlend,
            label: "places-wgpu-world-local-blend",
            ..blend
        })
    });
    let water_sheet = main.then(|| {
        build(WorldPipelineVariant {
            shader_kind: WorldShaderKind::LocalAtlas,
            label: "places-wgpu-water-sheet",
            ..blend
        })
    });
    ModelPipelines {
        two_sided,
        local_atlas,
        local_blend,
        water_sheet,
        opaque_culled,
        emission_culled,
        opaque_culled_reflected,
        emission_culled_reflected,
    }
}

/// Immutable device/layout snapshot for the existing character worker. It
/// owns no map, surface, upload queue or SDL state.
#[derive(PartialEq)]
pub(in crate::engine::render::wgpu) struct CharacterBlendPreparation {
    camera: wgpu::BindGroupLayout,
    lights: wgpu::BindGroupLayout,
    state: (wgpu::TextureFormat, wgpu::FrontFace, bool),
}

pub(in crate::engine::render::wgpu) struct PreparedCharacterBlend {
    preparation: CharacterBlendPreparation,
    pipelines: Option<[wgpu::RenderPipeline; 2]>,
}

impl CharacterBlendPreparation {
    pub(in crate::engine::render::wgpu) fn build(
        self,
        device: &wgpu::Device,
        texture: &wgpu::BindGroupLayout,
        material: &wgpu::BindGroupLayout,
    ) -> PreparedCharacterBlend {
        let pipelines = build_character_blend_pipelines(
            device,
            [&self.camera, texture, material, &self.lights],
            self.state,
        );
        PreparedCharacterBlend {
            preparation: self,
            pipelines,
        }
    }
}

/// Immutable programs/layouts shared only by identical target/raster families.
/// Cameras, lighting bindings, water and sorting remain private to each view.
pub(super) struct WorldPrograms {
    pub(super) character_blend: std::sync::OnceLock<Option<[wgpu::RenderPipeline; 2]>>,
    front_face: wgpu::FrontFace,
    raw_target: bool,
    instanced: Option<InstancePipelines>,
    pub(super) models: ModelPipelines,
    opaque: wgpu::RenderPipeline,
    cutout: wgpu::RenderPipeline,
    translucent: wgpu::RenderPipeline,
    emission: wgpu::RenderPipeline,
    emission_cutout: wgpu::RenderPipeline,
    emission_blend: wgpu::RenderPipeline,
    pub(super) camera_layout: wgpu::BindGroupLayout,
    pub(super) lights_layout: wgpu::BindGroupLayout,
    pub(super) format: wgpu::TextureFormat,
}

impl WorldPipeline {
    /// One validated shader module shared by all four target/raster sets.
    /// It is dropped after construction; no process/global shader cache is added.
    pub(in crate::engine::render::wgpu) fn shader(device: &wgpu::Device) -> wgpu::ShaderModule {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("places-wgpu-world-shader"),
            source: wgpu::ShaderSource::Wgsl(world_shader_source(
                device.limits().max_bind_groups >= 6,
            )),
        })
    }

    /// Builds one world pipeline set with explicit raster state.
    ///
    /// The reflection capture sets use this: the probe set renders with no
    /// culling (the reference never enables it in a capture) and the planar set
    /// additionally reverses the front face, because mirroring the camera flips
    /// every triangle's winding and the reference's `glFrontFace(GL_CW)` during
    /// the planar capture is what keeps `gl_FrontFacing` (and therefore the
    /// shader's normal flip) meaning the same thing.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "one pipeline set's full raster state, all explicit"
    )] // one pipeline set's full raster state, all explicit
    pub fn with_state(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        format: wgpu::TextureFormat,
        texture_layout: &wgpu::BindGroupLayout,
        material_layout: &wgpu::BindGroupLayout,
        environment_layout: &wgpu::BindGroupLayout,
        front_face: wgpu::FrontFace,
        cull_opaque: bool,
        raw_target: bool,
    ) -> Self {
        let bind_group_layout = world_camera_bind_group_layout(device, format == DEPTH_FORMAT);
        // Group 4 is the frame's attached-light array: created with the
        // pipeline set and shared by every variant, so binding it is one call
        // per pass.
        let lights_layout = dynamic_lights_bind_group_layout(device);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("places-wgpu-world-pipeline-layout"),
            bind_group_layouts: &[
                Some(&bind_group_layout),
                Some(texture_layout),
                Some(material_layout),
                Some(environment_layout),
                Some(&lights_layout),
            ],
            immediate_size: 0,
        });
        let models = build_model_pipelines(
            device,
            &pipeline_layout,
            shader,
            format,
            (front_face, raw_target),
        );
        let model_layouts = [
            &bind_group_layout,
            texture_layout,
            material_layout,
            environment_layout,
            &lights_layout,
        ];
        let instanced = (device.limits().max_bind_groups >= 6).then(|| {
            build_prop_pipelines(
                device,
                shader,
                model_layouts,
                (format, front_face, raw_target),
            )
        });
        let [
            opaque,
            cutout,
            translucent,
            emission,
            emission_blend,
            emission_cutout,
        ] = build_world_variants(
            device,
            &pipeline_layout,
            shader,
            (format, front_face, raw_target, cull_opaque),
        );
        Self::from_programs(
            device,
            std::sync::Arc::new(WorldPrograms {
                character_blend: std::sync::OnceLock::new(),
                front_face,
                raw_target,
                instanced,
                models,
                opaque,
                cutout,
                translucent,
                emission,
                emission_cutout,
                emission_blend,
                camera_layout: bind_group_layout,
                lights_layout,
                format,
            }),
        )
    }

    /// Reuse immutable GPU programs while allocating independent view state.
    pub(in crate::engine::render::wgpu) fn fork(&self, device: &wgpu::Device) -> Self {
        Self::from_programs(device, std::sync::Arc::clone(&self.programs))
    }

    pub(in crate::engine::render::wgpu) fn character_blend_preparation(
        &self,
    ) -> Option<CharacterBlendPreparation> {
        (self.programs.character_blend.get().is_none() && self.programs.format != DEPTH_FORMAT)
            .then(|| CharacterBlendPreparation {
                camera: self.programs.camera_layout.clone(),
                lights: self.programs.lights_layout.clone(),
                state: (
                    self.programs.format,
                    self.programs.front_face,
                    self.programs.raw_target,
                ),
            })
    }

    pub(in crate::engine::render::wgpu) fn install_character_blend(
        &self,
        prepared: &PreparedCharacterBlend,
    ) {
        if self.programs.camera_layout == prepared.preparation.camera
            && self.programs.lights_layout == prepared.preparation.lights
            && (
                self.programs.format,
                self.programs.front_face,
                self.programs.raw_target,
            ) == prepared.preparation.state
        {
            let _installed = self
                .programs
                .character_blend
                .set(prepared.pipelines.clone());
        }
    }

    /// Compile the dedicated shader only for scenes with compatible BLEND
    /// characters; ordinary worlds retain their existing pipeline set.
    pub fn prepare_character_blend(
        &self,
        device: &wgpu::Device,
        texture: &wgpu::BindGroupLayout,
        material: &wgpu::BindGroupLayout,
    ) {
        if self.programs.character_blend.get().is_none() && self.programs.format != DEPTH_FORMAT {
            let _prepared = self.programs.character_blend.get_or_init(|| {
                build_character_blend_pipelines(
                    device,
                    [
                        &self.programs.camera_layout,
                        texture,
                        material,
                        &self.programs.lights_layout,
                    ],
                    (
                        self.programs.format,
                        self.programs.front_face,
                        self.programs.raw_target,
                    ),
                )
            });
        }
    }

    /// The visibility pass uses the ordinary world draw and alpha contracts.
    #[must_use]
    pub fn shadow(
        device: &wgpu::Device,
        texture_layout: &wgpu::BindGroupLayout,
        material_layout: &wgpu::BindGroupLayout,
        environment_layout: &wgpu::BindGroupLayout,
    ) -> Self {
        let shader = Self::shader(device);
        Self::with_state(
            device,
            &shader,
            DEPTH_FORMAT,
            texture_layout,
            material_layout,
            environment_layout,
            wgpu::FrontFace::Ccw,
            false,
            true,
        )
    }

    /// The colour target format these pipelines' fragment state was built for.
    #[must_use]
    pub fn format(&self) -> wgpu::TextureFormat {
        self.programs.format
    }

    /// The pipeline one material pass submits through.
    pub(super) fn prop_pipeline_for(
        &self,
        pass: BatchPass,
        emission: bool,
    ) -> &wgpu::RenderPipeline {
        let index = match (pass, emission) {
            (BatchPass::Opaque, false) => 0,
            (BatchPass::Cutout, false) => 1,
            (BatchPass::Translucent, false) => 2,
            (BatchPass::Opaque, true) => 3,
            (BatchPass::Translucent, true) => 4,
            (BatchPass::Cutout, true) => 5,
        };
        self.programs
            .instanced
            .as_ref()
            .and_then(|pipelines| pipelines.passes.get(index))
            .unwrap_or(&self.programs.opaque)
    }

    pub(super) fn rigid_pipeline_for(
        &self,
        pass: BatchPass,
        emission: bool,
        double_sided: bool,
        reflected: Option<bool>,
    ) -> &wgpu::RenderPipeline {
        let index = match (entity_cull_mode(pass, double_sided, reflected), emission) {
            (EntityCullMode::Regular, false) => Some(0),
            (EntityCullMode::Regular, true) => Some(1),
            (EntityCullMode::Reflected, false) => Some(2),
            (EntityCullMode::Reflected, true) => Some(3),
            (EntityCullMode::TwoSided, _) if pass == BatchPass::Opaque => {
                if let Some(pipelines) = &self.programs.instanced {
                    return self.two_sided(&pipelines.rigid, emission);
                }
                None
            }
            (EntityCullMode::TwoSided, _) => None,
        };
        index
            .and_then(|slot| {
                self.programs
                    .instanced
                    .as_ref()
                    .and_then(|pipelines| pipelines.entities.get(slot))
            })
            .unwrap_or_else(|| self.prop_pipeline_for(pass, emission))
    }

    fn two_sided<'a>(
        &self,
        models: &'a TwoSidedPipelines,
        emission: bool,
    ) -> &'a wgpu::RenderPipeline {
        if emission {
            return &models.emission;
        }
        if self.path_views[0] != self.path_fallback
            && let Some(resolved) = &models.resolved
        {
            return resolved;
        }
        &models.opaque
    }

    pub(in crate::engine::render::wgpu) fn local_architecture(&self) -> bool {
        #[cfg(feature = "visual-diagnostics")]
        if !self.visual_diagnostic.is_final() {
            return false;
        }
        self.local_atlas && self.path_views[0] != self.path_fallback
    }

    pub(super) fn architecture_pipeline(
        &self,
        pass: BatchPass,
        cutaway: bool,
        emission: bool,
    ) -> &wgpu::RenderPipeline {
        if emission {
            return self.emission_pipeline_for(pass);
        }
        if cutaway {
            return self.pipeline_for(pass);
        }
        if self.local_architecture() {
            let models = &self.programs.models;
            let local = match pass {
                BatchPass::Opaque => models.local_atlas.as_ref(),
                BatchPass::Translucent => models.local_blend.as_ref(),
                BatchPass::Cutout => None,
            };
            if let Some(program) = local {
                return program;
            }
        }
        // Gameplay architecture shares the two-sided opaque model layout.
        if pass == BatchPass::Opaque {
            self.two_sided(&self.programs.models.two_sided, false)
        } else {
            self.pipeline_for(pass)
        }
    }

    pub(super) fn pipeline_for(&self, pass: BatchPass) -> &wgpu::RenderPipeline {
        match pass {
            BatchPass::Opaque => &self.programs.opaque,
            BatchPass::Cutout => &self.programs.cutout,
            BatchPass::Translucent => &self.programs.translucent,
        }
    }

    /// The emissive-pass pipeline matching one material pass.
    pub(super) fn emission_pipeline_for(&self, pass: BatchPass) -> &wgpu::RenderPipeline {
        match pass {
            BatchPass::Cutout => &self.programs.emission_cutout,
            BatchPass::Opaque => &self.programs.emission,
            BatchPass::Translucent => &self.programs.emission_blend,
        }
    }

    /// Selects sidedness only for opaque entity materials with a safe transform.
    pub(super) fn entity_pipeline_for(
        &self,
        pass: BatchPass,
        emission: bool,
        double_sided: bool,
        reflected: Option<bool>,
    ) -> &wgpu::RenderPipeline {
        match entity_cull_mode(pass, double_sided, reflected) {
            EntityCullMode::Regular if emission => &self.programs.models.emission_culled,
            EntityCullMode::Regular => &self.programs.models.opaque_culled,
            EntityCullMode::Reflected if emission => {
                &self.programs.models.emission_culled_reflected
            }
            EntityCullMode::Reflected => &self.programs.models.opaque_culled_reflected,
            EntityCullMode::TwoSided if matches!(pass, BatchPass::Opaque) && emission => {
                &self.programs.models.two_sided.emission
            }
            EntityCullMode::TwoSided if matches!(pass, BatchPass::Opaque) => {
                self.two_sided(&self.programs.models.two_sided, false)
            }
            EntityCullMode::TwoSided if emission => self.emission_pipeline_for(pass),
            EntityCullMode::TwoSided => self.pipeline_for(pass),
        }
    }
}
