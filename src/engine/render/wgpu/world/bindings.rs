//! Camera, environment and light uniforms, layouts and per-view bindings.

use super::super as gpu;
use super::WorldPipeline;
use super::pipelines::WorldPrograms;
use bytemuck::{Pod, Zeroable};
use glam::Mat4;
use gpu::surface::DEPTH_FORMAT;

/// The frame camera uniform: the corrected view-projection and the eye.
///
/// WGSL layout
///
/// ```text
/// offset  0  view_projection  mat4x4<f32>  64 bytes
/// offset 64  position         vec3<f32>    12 bytes
/// offset 76  view_mode f32
/// ------------------------------------------------ 80 bytes, align 16
/// ```
///
/// The eye position completes the reference's sheen term: it computes its view
/// vector from `u_camera_pos - v_world_pos`, and the world fragment stage needs
/// the same world-space camera point. `align(16)` makes the Rust layout
/// the WGSL uniform layout explicitly instead of relying on the default
/// alignment of an `[[f32; 4]; 4]` array.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct CameraUniform {
    /// Column-major view-projection, as WGSL's `mat4x4<f32>` expects.
    pub view_projection: [[f32; 4]; 4],
    /// World-space eye position, the reference's `u_camera_pos`.
    pub position: [f32; 3],
    /// Negative for neutral editor inspection, zero for normal play.
    pub view_mode: f32,
    /// World half-space retained by a planar capture; zero disables clipping.
    pub clip_plane: [f32; 4],
}

impl CameraUniform {
    /// The uniform value for one prepared frame: matrix and eye.
    #[must_use]
    pub const fn new(matrix: Mat4, eye: glam::Vec3) -> Self {
        Self {
            view_projection: matrix.to_cols_array_2d(),
            position: [eye.x, eye.y, eye.z],
            view_mode: 0.0,
            clip_plane: [0.0; 4],
        }
    }

    /// Retains the supplied world half-space without changing projection/depth.
    #[must_use]
    pub const fn with_clip_plane(mut self, plane: [f32; 4]) -> Self {
        self.clip_plane = plane;
        self
    }

    /// Apply the neutral authoring view to the editor camera only.
    #[must_use]
    pub const fn with_inspection(mut self, inspect: bool) -> Self {
        self.view_mode = if inspect { -1.0 } else { 0.0 };
        self
    }

    /// Positive selectors are reserved for development diagnostics.
    #[cfg(feature = "visual-diagnostics")]
    #[must_use]
    fn with_visual_diagnostic(mut self, mode: gpu::diagnostics::VisualDiagnosticMode) -> Self {
        if mode.code() != 0 {
            self.view_mode = f32::from(mode.code());
        }
        self
    }
}

/// Bytes one camera uniform occupies.
pub const CAMERA_UNIFORM_SIZE: u64 = gpu::buffer_element_bytes::<CameraUniform>();

/// True when the two uniforms carry the same bits for every field the shader
/// reads.
///
/// Bit comparison rather than `==` keeps the predicate exact (a one-ULP camera
/// change still updates the buffer), including switches with a stationary eye.
fn camera_uniform_same_bits(left: &CameraUniform, right: &CameraUniform) -> bool {
    let bits = |matrix: [[f32; 4]; 4]| matrix.map(|column| column.map(f32::to_bits));
    bits(left.view_projection) == bits(right.view_projection)
        && left.position.map(f32::to_bits) == right.position.map(f32::to_bits)
        && left.clip_plane.map(f32::to_bits) == right.clip_plane.map(f32::to_bits)
        && left.view_mode.to_bits() == right.view_mode.to_bits()
}

/// True when `next` must be written over `previous`.
///
/// A still camera and unchanged presentation mode need no buffer write.
#[must_use]
pub fn camera_uniform_changed(previous: Option<CameraUniform>, next: CameraUniform) -> bool {
    previous.is_none_or(|previous_uniform| !camera_uniform_same_bits(&previous_uniform, &next))
}

/// One regional fog volume, as the fragment shader reads it: 64 bytes.
///
/// In WGSL, `min_falloff` is the box minimum corner and
/// the horizontal soft edge in metres (`.w`); `max_top` the box maximum corner
/// and the world Y the layer fades to zero at (`.w`); `color_density` the
/// colour the layer mixes towards and its density per metre (`.a`);
/// `ground_pad.x` the world Y the full-density ground layer starts at. The
/// padding lanes are never read.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct FogRegionUniform {
    /// `xyz` the box minimum corner, `w` the horizontal falloff in metres.
    pub min_falloff: [f32; 4],
    /// `xyz` the box maximum corner, `w` the fade-to-zero world Y.
    pub max_top: [f32; 4],
    /// `rgb` the mix-to colour, `a` the density per metre.
    pub color_density: [f32; 4],
    /// `x` the ground layer base; `yzw` never read.
    pub ground_pad: [f32; 4],
}

impl FogRegionUniform {
    /// The all-zero value an unused slot carries.
    pub const ZERO: Self = Self {
        min_falloff: [0.0; 4],
        max_top: [0.0; 4],
        color_density: [0.0; 4],
        ground_pad: [0.0; 4],
    };

    /// Packs one resolved region.
    #[must_use]
    pub const fn new(region: &crate::engine::render::cpu::atmosphere::FogRegion) -> Self {
        Self {
            min_falloff: [
                region.min[0],
                region.min[1],
                region.min[2],
                region.falloff_m,
            ],
            max_top: [region.max[0], region.max[1], region.max[2], region.top_y],
            color_density: [
                region.color[0],
                region.color[1],
                region.color[2],
                region.density,
            ],
            ground_pad: [region.ground_y, 0.0, 0.0, 0.0],
        }
    }
}

/// Group 3, binding 0, mirrored by `Environment` in world.wgsl.
/// Transforms and actor offsets vary per draw. Direct and indirect lighting
/// are shared by all surfaces through the live scene buffers.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct EnvironmentUniform {
    // Keep all receiver fields in one aligned prefix in both Rust and
    // world.wgsl. The atmosphere starts at fog_color.
    /// The reference's `u_model`: the object transform. The identity for the
    /// static world and for props (whose vertices are already in world space);
    /// the moving transform for a dynamic object.
    pub model: [[f32; 4]; 4],
    /// Padded columns of the inverse-transpose model matrix.
    pub normal_model: [[f32; 4]; 3],
    /// Current actor's visibility root, or zero for non-actors.
    pub posed_root: f32,
    /// One-based offset into current posed vertex accessibility.
    pub posed_ambient_base: f32,
    /// Per-instance opacity multiplier, `0..=1`. `1.0` for the static world and
    /// for every draw without a fade; a character instance installs its
    /// clamped fade opacity here, which the shader multiplies into the fragment
    /// alpha. Straight-alpha scene and bloom blending apply that coverage once.
    pub opacity: f32,
    /// Rigid instances can change scale without rebuilding the material.
    pub local_probes: u32,
    /// The reference's `u_fog_color`.
    pub fog_color: [f32; 3],
    /// The reference's `u_fog_density`.
    pub fog_density: f32,
    /// The reference's `u_fog_reference_y`.
    pub fog_reference_y: f32,
    /// The reference's `u_fog_height_gain`.
    pub fog_height_gain: f32,
    /// Number of valid entries in [`Self::fog_regions`], `0..=MAX_FOG_REGIONS`.
    /// The quality preset decides how many authored regions are uploaded; the
    /// shader loop is bounded by this word, so a preset change is a uniform
    /// write with no rebuild.
    pub fog_region_count: u32,
    /// One-based index into the frame's entity lobes. Zero selects world lighting.
    pub entity_slot: u32,
    /// The reference's `u_planar_matrix`: the mirrored view-projection, or the
    /// identity when no plane is active.
    pub planar_matrix: [[f32; 4]; 4],
    /// The reference's `u_planar_plane`: `xyz` the unit normal, `w` the offset.
    /// `[0, 0, 1, 0]` when no plane is active.
    pub planar_plane: [f32; 4],
    /// The level's regional fog volumes, the live ones first in authoring
    /// order. Every unused slot is [`FogRegionUniform::ZERO`], so a shader that
    /// read past `fog_region_count` would add no fog.
    pub fog_regions: [FogRegionUniform; crate::engine::level::MAX_FOG_REGIONS],
    pub storm: crate::engine::render::cpu::storm::StormUniform,
}

impl EnvironmentUniform {
    #[must_use]
    pub const fn new(fog: crate::engine::render::cpu::atmosphere::FogState) -> Self {
        Self {
            fog_color: fog.color,
            fog_density: fog.density,
            fog_reference_y: fog.reference_y,
            fog_height_gain: fog.height_gain,
            posed_root: 0.0,
            posed_ambient_base: 0.0,
            planar_matrix: Mat4::IDENTITY.to_cols_array_2d(),
            planar_plane: [0.0, 0.0, 1.0, 0.0],
            model: Mat4::IDENTITY.to_cols_array_2d(),
            normal_model: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ],
            opacity: 1.0,
            fog_region_count: 0,
            local_probes: 0,
            entity_slot: 0,
            fog_regions: [FogRegionUniform::ZERO; crate::engine::level::MAX_FOG_REGIONS],
            storm: crate::engine::render::cpu::storm::StormUniform {
                color_density: [0.0; 4],
                count: [0; 4],
                shelters: [crate::engine::render::cpu::storm::StormShelter {
                    min: [0.0; 4],
                    max: [0.0; 4],
                    roof: [0.0; 4],
                }; crate::engine::weather::MAX_STORM_SHELTERS],
            },
        }
    }

    /// Selects this receiving character's current opaque posed geometry.
    #[must_use]
    pub const fn with_posed_visibility_root(mut self, root: f32) -> Self {
        // Zero disables it; a negative root records unavailable geometry.
        self.posed_root = root;
        self
    }

    /// Vertex accessibility base plus one; zero preserves the fragment fallback.
    #[must_use]
    pub const fn with_posed_ambient_base(mut self, base: f32) -> Self {
        self.posed_ambient_base = base;
        self
    }

    /// The same environment with the level's regional fog installed.
    ///
    /// `regions` is the resolved authoring-order list and `cap` the quality
    /// preset's upload budget; only the first `min(len, cap)` entries reach the
    /// shader, the count word bounds the fragment loop, and every further slot
    /// is cleared. A level with no regions leaves the word at zero and the
    /// whole array zeroed, which is the historical environment bit for bit.
    #[must_use]
    pub fn with_fog_regions(
        mut self,
        regions: &[crate::engine::render::cpu::atmosphere::FogRegion],
        cap: usize,
    ) -> Self {
        self.fog_regions = [FogRegionUniform::ZERO; crate::engine::level::MAX_FOG_REGIONS];
        let count = regions
            .len()
            .min(cap)
            .min(crate::engine::level::MAX_FOG_REGIONS);
        self.fog_region_count = u32::try_from(count).unwrap_or(u32::MAX);
        for (slot, region) in self.fog_regions.iter_mut().zip(regions.iter().take(count)) {
            *slot = FogRegionUniform::new(region);
        }
        self
    }

    /// The same environment with one frame's active planar mirror installed.
    #[must_use]
    pub const fn with_planar(mut self, matrix: Mat4, plane: [f32; 4]) -> Self {
        self.planar_matrix = matrix.to_cols_array_2d();
        self.planar_plane = plane;
        self
    }

    /// The same environment with an object transform installed (dynamic path).
    #[must_use]
    pub fn with_model(mut self, model: Mat4) -> Self {
        self.set_model(model);
        self
    }

    pub(in crate::engine::render::wgpu) fn set_model(&mut self, model: Mat4) {
        self.model = model.to_cols_array_2d();
        let inverse =
            crate::engine::render::cpu::normal::inverse_transpose(model).unwrap_or(Mat4::IDENTITY);
        let columns = inverse.to_cols_array_2d();
        let [x, y, z, _translation] = columns;
        self.normal_model = [x, y, z];
    }

    /// The same environment with a per-instance opacity multiplier installed
    /// (the character path's fade).
    ///
    /// The value is clamped to `0..=1`; a non-finite value is treated as fully
    /// opaque so a malformed fade can never blank a draw or poison the uniform.
    /// `1.0` — the static world's value — leaves every shader term unchanged.
    #[must_use]
    pub const fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = Self::clamp_opacity(opacity);
        self
    }

    pub(in crate::engine::render::wgpu) const fn clamp_opacity(opacity: f32) -> f32 {
        if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        }
    }
}

/// Bytes one environment uniform occupies.
pub const ENVIRONMENT_UNIFORM_SIZE: u64 = gpu::buffer_element_bytes::<EnvironmentUniform>();

/// Projection of the local beam's dedicated depth map. Both beams' actual
/// radiometry and membership live in the common source buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct BeamUniform {
    pub view_projection: [[f32; 4]; 4],
    pub position_range: [f32; 4],
}

impl BeamUniform {
    pub fn new(
        beam: Option<crate::engine::render::cpu::Flashlight>,
        depth: Option<&gpu::flashlight::FlashlightShadow>,
    ) -> Self {
        let Some((light, shadow)) = beam.zip(depth) else {
            return Self::zeroed();
        };
        Self {
            view_projection: shadow.frame.view_projection.to_cols_array_2d(),
            position_range: light.position.extend(light.range).to_array(),
        }
    }
}

/// Bytes one dynamic-lights uniform occupies.
const BEAM_UNIFORM_SIZE: u64 = gpu::buffer_element_bytes::<BeamUniform>();

pub(super) fn world_camera_bind_group_layout(
    device: &wgpu::Device,
    shadow: bool,
) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("places-wgpu-world-camera-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                // The fragment stage reads `camera.position` for the sheen's
                // view vector, so the uniform is visible to both stages.
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: shadow,
                    min_binding_size: wgpu::BufferSize::new(CAMERA_UNIFORM_SIZE),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(gpu::buffer_element_bytes::<
                        gpu::water::Uniform,
                    >()),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 6,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 7,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(
                        gpu::lighting::receiver_history::RECORD_BYTES,
                    ),
                },
                count: None,
            },
        ],
    })
}

/// The group-4 bind group layout: the frame's attached-light uniform.
///
/// Created once per world pipeline rebuild and shared by every pipeline that
/// samples the world shader; the bind group below is rebuilt with it because a
/// buffer binding is tied to one device buffer.
#[must_use]
const fn readonly_storage_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    size: u64,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(size),
        },
        count: None,
    }
}

pub fn dynamic_lights_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("places-wgpu-world-lights-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(BEAM_UNIFORM_SIZE),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                count: None,
            },
            readonly_storage_entry(3, wgpu::ShaderStages::FRAGMENT, 16),
            readonly_storage_entry(4, wgpu::ShaderStages::FRAGMENT, 16),
            readonly_storage_entry(5, wgpu::ShaderStages::FRAGMENT, 48),
            readonly_storage_entry(6, wgpu::ShaderStages::FRAGMENT, 48),
            readonly_storage_entry(8, wgpu::ShaderStages::FRAGMENT, 96),
            readonly_storage_entry(9, wgpu::ShaderStages::FRAGMENT, 16),
            readonly_storage_entry(7, wgpu::ShaderStages::VERTEX, 16),
            readonly_storage_entry(
                16,
                wgpu::ShaderStages::VERTEX,
                gpu::lighting::entities::LIGHT_BYTES,
            ),
            readonly_storage_entry(10, wgpu::ShaderStages::FRAGMENT, gpu::lighting::MIN_BYTES),
            readonly_storage_entry(11, wgpu::ShaderStages::FRAGMENT, 4),
            wgpu::BindGroupLayoutEntry {
                binding: 13,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 14,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(gpu::lighting::VIEW_BYTES),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 15,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 12,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: None,
            },
        ],
    })
}

/// The group-3 layout exposes transforms, fog, reflection images and lighting resources.
///
/// Created once per renderer and shared by every world pipeline rebuild, so a
/// changed surface format never invalidates an environment binding.
#[must_use]
pub fn environment_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    environment_layout_with_buffer(device, wgpu::BufferBindingType::Uniform)
}

pub(in crate::engine::render::wgpu) fn environment_storage_layout(
    device: &wgpu::Device,
) -> wgpu::BindGroupLayout {
    environment_layout_with_buffer(device, wgpu::BufferBindingType::Storage { read_only: true })
}

fn environment_layout_with_buffer(
    device: &wgpu::Device,
    buffer_kind: wgpu::BufferBindingType,
) -> wgpu::BindGroupLayout {
    let texture =
        |binding: u32, dimension: wgpu::TextureViewDimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: dimension,
                multisampled: false,
            },
            count: None,
        };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("places-wgpu-environment-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                // The vertex stage reads `model`; the fragment stage reads the
                // light switch, scale, fog and planar mirror.
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: buffer_kind,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(ENVIRONMENT_UNIFORM_SIZE),
                },
                count: None,
            },
            texture(1, wgpu::TextureViewDimension::Cube),
            texture(4, wgpu::TextureViewDimension::Cube),
            texture(5, wgpu::TextureViewDimension::D2),
            wgpu::BindGroupLayoutEntry {
                binding: 7,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(gpu::caustics::MIN_BUFFER_BYTES),
                },
                count: None,
            },
            texture(8, wgpu::TextureViewDimension::D2),
            wgpu::BindGroupLayoutEntry {
                binding: 9,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 6,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

/// Builds one group-3 bind group from the environment's textures and uniform.
///
/// The live view has both local cubes. Capture passes use fallback images.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "one group-3 binding assembler; every view is a distinct slot"
)] // one group-3 binding assembler; every view is a distinct slot
pub fn environment_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniform: &wgpu::Buffer,
    [probe, other]: [&wgpu::TextureView; 2],
    planar: &wgpu::TextureView,
    reflection_sampler: &wgpu::Sampler,
    caustics: &gpu::caustics::Caustics,
    caustics_sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("places-wgpu-environment"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(other),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(probe),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(planar),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::Sampler(reflection_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: caustics.buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 8,
                resource: wgpu::BindingResource::TextureView(caustics.texture.view()),
            },
            wgpu::BindGroupEntry {
                binding: 9,
                resource: wgpu::BindingResource::Sampler(caustics_sampler),
            },
        ],
    })
}

pub(in crate::engine::render::wgpu) fn create_dynamic_lights_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
) -> (wgpu::Buffer, wgpu::BindGroup, wgpu::Sampler) {
    let lights_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("places-wgpu-world-lights"),
        size: BEAM_UNIFORM_SIZE,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let fallback = gpu::flashlight::depth_texture(device, 1);
    let fallback_view = fallback.create_view(&wgpu::TextureViewDescriptor::default());
    let lights_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("places-flashlight-shadow-sampler"),
        compare: Some(wgpu::CompareFunction::LessEqual),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let visibility = gpu::lighting_visibility::StaticVisibility::new(device);
    let lights_bind_group = dynamic_lights_binding(
        device,
        layout,
        &lights_buffer,
        &fallback_view,
        &lights_sampler,
        &visibility,
    );
    (lights_buffer, lights_bind_group, lights_sampler)
}

pub(in crate::engine::render::wgpu) fn dynamic_lights_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    buffer: &wgpu::Buffer,
    shadow: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
    visibility: &gpu::lighting_visibility::StaticVisibility,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("places-wgpu-world-lights-binding"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(shadow),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: visibility.scene.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: visibility.rigid.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: visibility.posed.nodes.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: visibility.posed.triangles.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 8,
                resource: visibility.instances.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 9,
                resource: visibility.posed.materials.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: visibility.posed.ambient.output.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 16,
                resource: visibility.live.entity_lobes.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 10,
                resource: visibility.live.lights.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 11,
                resource: visibility.live.clusters.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 12,
                resource: wgpu::BindingResource::TextureView(&visibility.live.depth),
            },
            wgpu::BindGroupEntry {
                binding: 13,
                resource: wgpu::BindingResource::TextureView(&visibility.live.volume.pool),
            },
            wgpu::BindGroupEntry {
                binding: 14,
                resource: visibility.live.volume.info.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 15,
                resource: wgpu::BindingResource::Sampler(&visibility.live.volume.sampler),
            },
        ],
    })
}

impl WorldPipeline {
    pub(super) fn from_programs(
        device: &wgpu::Device,
        programs: std::sync::Arc<WorldPrograms>,
    ) -> Self {
        let camera_buffer = Self::camera_buffer(device);
        let water_buffer = gpu::water::uniform_buffer(device);
        let refraction_fallback = gpu::refraction::Snapshot::fallback(device);
        let zero = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("empty-paths"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Uint,
                texture_binding_view_dimension: None,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        let path_views = [
            zero.clone(),
            zero.clone(),
            refraction_fallback.color_view.clone(),
        ];
        let shadow_memo = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("empty-receiver-shadow-history"),
            size: gpu::lighting::receiver_history::RECORD_BYTES,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let bind_group = Self::camera_binding(
            device,
            &programs.camera_layout,
            &camera_buffer,
            &water_buffer,
            &refraction_fallback,
            &path_views,
            &shadow_memo,
        );
        // Zero-initialized capture buffers see no attached lights.
        let (lights_buffer, lights_bind_group, lights_sampler) =
            create_dynamic_lights_binding(device, &programs.lights_layout);
        Self {
            programs,
            local_atlas: false,
            bind_group,
            camera_buffer,
            water_buffer,
            refraction_fallback,
            path_fallback: zero,
            memo_empty: shadow_memo.clone(),
            shadow_memo,
            path_views,
            refraction_binding: None,
            refraction_views: None,
            lights_buffer,
            lights_bind_group,
            lights_sampler,
            lighting_visibility_bound: None,
            uploaded: None,
            uploaded_lights: None,
            transparent_scratch: std::cell::RefCell::new(Vec::new()),
            #[cfg(feature = "visual-diagnostics")]
            visual_diagnostic: gpu::diagnostics::VisualDiagnosticMode::Final,
        }
    }

    pub(in crate::engine::render::wgpu) fn shadow_cameras(
        &self,
        device: &wgpu::Device,
        cameras: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        Self::camera_binding(
            device,
            &self.programs.camera_layout,
            cameras,
            &self.water_buffer,
            &self.refraction_fallback,
            &self.path_views,
            &self.shadow_memo,
        )
    }

    fn camera_buffer(device: &wgpu::Device) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-wgpu-world-camera"),
            size: CAMERA_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn camera_binding(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        camera: &wgpu::Buffer,
        water: &wgpu::Buffer,
        snapshot: &gpu::refraction::Snapshot,
        [positions, directions, answers]: &[wgpu::TextureView; 3],
        shadow_memo: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("places-world-refraction-camera"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: camera,
                        offset: 0,
                        size: wgpu::BufferSize::new(CAMERA_UNIFORM_SIZE),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: water.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&snapshot.color_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&snapshot.depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(positions),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(directions),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(answers),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: shadow_memo.as_entire_binding(),
                },
            ],
        })
    }

    pub(in crate::engine::render::wgpu) fn bind_receivers(
        &mut self,
        device: &wgpu::Device,
        paths: Option<&gpu::lighting::receivers::Receivers>,
        history: Option<&wgpu::Buffer>,
    ) {
        let [input, normals, answers] = paths.map_or(
            [
                &self.path_fallback,
                &self.path_fallback,
                &self.refraction_fallback.color_view,
            ],
            |image| [&image.input, &image.normals, &image.answers],
        );
        let shadows = history.unwrap_or(&self.memo_empty);
        if &self.path_views[0] == input && shadows == &self.shadow_memo {
            return;
        }
        self.path_views = [input.clone(), normals.clone(), answers.clone()];
        self.shadow_memo = shadows.clone();
        self.refraction_binding = None;
        self.refraction_views = None;
        self.bind_group = Self::camera_binding(
            device,
            &self.programs.camera_layout,
            &self.camera_buffer,
            &self.water_buffer,
            &self.refraction_fallback,
            &self.path_views,
            &self.shadow_memo,
        );
    }

    /// Rebinds only on snapshot lifetime/size changes, never per object or frame.
    pub fn bind_refraction(
        &mut self,
        device: &wgpu::Device,
        snapshot: Option<&gpu::refraction::Snapshot>,
    ) {
        let unchanged = match (self.refraction_views.as_ref(), snapshot) {
            (None, None) => true,
            (Some((color, depth)), Some(image)) => {
                *color == image.color_view && *depth == image.depth_view
            }
            _ => false,
        };
        if unchanged {
            return;
        }
        self.refraction_binding = snapshot.map(|image| {
            Self::camera_binding(
                device,
                &self.programs.camera_layout,
                &self.camera_buffer,
                &self.water_buffer,
                image,
                &self.path_views,
                &self.shadow_memo,
            )
        });
        self.refraction_views =
            snapshot.map(|image| (image.color_view.clone(), image.depth_view.clone()));
    }

    /// Opaque draws never bind the scene depth as an SRV. The shared view is
    /// selected only in the explicitly read-only transparency pass.
    pub(super) fn bind_camera<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, refraction: bool) {
        // A shadow face binds its dynamic offset once for every draw class.
        if self.programs.format != DEPTH_FORMAT {
            let binding = if refraction {
                self.refraction_binding.as_ref().unwrap_or(&self.bind_group)
            } else {
                &self.bind_group
            };
            pass.set_bind_group(0, binding, &[]);
        }
    }

    /// A retained pipeline must not sample the fallback with the prior level's controls.
    pub fn clear_refraction_controls(&self, queue: &wgpu::Queue) {
        self.upload_refraction(queue, &gpu::water::Uniform::zeroed());
    }

    pub fn upload_refraction(&self, queue: &wgpu::Queue, uniform: &gpu::water::Uniform) {
        queue.write_buffer(&self.water_buffer, 0, bytemuck::bytes_of(uniform));
    }

    /// Bind the shared shadow texture once per pipeline lifetime.
    pub fn bind_lighting_visibility(
        &mut self,
        device: &wgpu::Device,
        view: &wgpu::TextureView,
        visibility: &gpu::lighting_visibility::StaticVisibility,
        key: (u64, u32, u64),
    ) {
        if self.lighting_visibility_bound == Some(key) {
            return;
        }
        self.lights_bind_group = dynamic_lights_binding(
            device,
            &self.programs.lights_layout,
            &self.lights_buffer,
            view,
            &self.lights_sampler,
            visibility,
        );
        self.lighting_visibility_bound = Some(key);
    }

    /// Uploads only changed light state, including transitions to an empty set.
    pub fn update_light_uniform(&mut self, queue: &wgpu::Queue, uniform: &BeamUniform) {
        if self.uploaded_lights.as_deref() != Some(uniform) {
            queue.write_buffer(&self.lights_buffer, 0, bytemuck::bytes_of(uniform));
            *self
                .uploaded_lights
                .get_or_insert_with(|| Box::new(*uniform))
                .as_mut() = *uniform;
        }
    }

    /// Uploads the frame's corrected view-projection and eye position when they
    /// changed.
    ///
    /// Both are one uniform, so a moved camera updates the whole value; the
    /// comparison is by the packed uniform, which keeps a still camera's frame
    /// from touching the buffer at all. See [`camera_uniform_changed`].
    pub fn upload_camera(&mut self, queue: &wgpu::Queue, camera: CameraUniform) {
        #[cfg(feature = "visual-diagnostics")]
        let uniform = camera.with_visual_diagnostic(self.visual_diagnostic);
        #[cfg(not(feature = "visual-diagnostics"))]
        let uniform = camera;
        if !camera_uniform_changed(self.uploaded, uniform) {
            return;
        }
        queue.write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&uniform));
        self.uploaded = Some(uniform);
    }

    /// Selects a development view for this pipeline's next camera upload.
    #[cfg(feature = "visual-diagnostics")]
    pub const fn set_visual_diagnostic(&mut self, mode: gpu::diagnostics::VisualDiagnosticMode) {
        self.visual_diagnostic = mode;
    }

    /// The exact selector last uploaded to this pipeline's camera binding.
    #[cfg(feature = "visual-diagnostics")]
    #[must_use]
    pub fn uploaded_visual_selector(&self) -> Option<f32> {
        self.uploaded.map(|uniform| uniform.view_mode)
    }
}
