//! Reflections: probe cubemaps, the planar mirror target and the capture
//! matrices.
//!
//! Two deliberately limited sources, both opt-in per material (see
//! [`crate::engine::materials::reflection`]):
//!
//! * **Local captures.** One unfiltered six-face scratch image is shared by
//!   the active anchors. Only complete views become visible, after filtering.
//!   Face order is +X/-X/+Y/-Y/+Z/-Z.
//! * **Planar mirrors.** A real second view of the level, mirrored through a
//!   plane derived from the geometry itself, with a tiered resolution, its own
//!   depth, rendered with the mirrored view-projection and a reversed front
//!   face (the reference's `glFrontFace(GL_CW)`, which compensates for the
//!   mirror flipping every triangle's winding). Allowed on Medium and Full.
//!
//! This module owns the GPU resources and the pure capture maths. The renderer
//! owns when a capture runs and which body it draws; the material modes are its
//! decision too, because a capture must suppress reflection sampling exactly
//! like the reference's `reflection_capture` flag.
//!
//! Captures and prefiltered mip chains use linear RGBA16F radiance. They have
//! no exposure, display curve or sRGB encode, and sampling returns linear HDR.

mod filter;
use super::lighting::receivers;
use crate::engine::lighting::reflection_probe::mip_levels_for;
use crate::engine::lighting::reflection_probe::{CUBE_FACE_DIRECTIONS, CUBE_FACE_UPS};
use crate::engine::lighting::reflections::refresh::{Face, PoolCapture};
use crate::engine::quality::{QualityLevel, ReflectionQuality};
use crate::engine::render::common::reflections::{
    ReflectionPlane, mirror_matrix, planar_target_size,
};
use crate::engine::render::common::view::{DrawableSize, MAX_REFLECTION_PROBES};
use crate::engine::spatial::{DepthRange, Frustum};

/// The format every reflection target uses.
///
/// Linear HDR capture/storage, shared by cubemaps and planar images.
pub const REFLECTION_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Cube face edge, in texels, at Reflections Full.
pub const PROBE_FACE_SIZE_FULL: u32 = 64;
/// Cube face edge, in texels, at Reflections Medium.
pub const PROBE_FACE_SIZE_MEDIUM: u32 = 48;
/// Small live cube for short-range, non-planar reflections.
pub const PROBE_FACE_SIZE_SIMPLE: u32 = 32;

/// The probe face edge a Reflections setting requests, or `None` for
/// [`ReflectionQuality::Off`] (which has no probe cubemaps at all).
///
/// The probe resolution is deliberately independent of [`crate::engine::quality::QualityLevel`]:
/// `Low + Reflections Full` keeps 64-texel probes, exactly like every other
/// combination that selects Full.
#[must_use]
pub const fn probe_face_size(quality: ReflectionQuality) -> Option<u32> {
    match quality {
        ReflectionQuality::Off => None,
        ReflectionQuality::Simple => Some(PROBE_FACE_SIZE_SIMPLE),
        ReflectionQuality::Medium => Some(PROBE_FACE_SIZE_MEDIUM),
        ReflectionQuality::Full => Some(PROBE_FACE_SIZE_FULL),
    }
}

/// The depth format every reflection target uses.
///
/// The same format as the main depth attachment, because the world pipelines
/// declare it in their depth-stencil state and a capture pass runs those same
/// pipelines. The reference uses a 16-bit renderbuffer for these targets; the
/// difference is depth precision only, and no capture samples its own depth.
pub const REFLECTION_DEPTH_FORMAT: wgpu::TextureFormat = super::surface::DEPTH_FORMAT;

/// The reference's probe projection: 90 degrees square, near 0.1, far 100,
/// with the one WebGPU capture correction.
///
/// The reference builds this with [`glam::camera::rh::proj::opengl::perspective`]
/// and renders into a GL FBO,
/// whose face image runs bottom-up: a world direction above the face centre
/// lands in a *higher* `t` row. WebGPU render targets store their first row at
/// the top, so a face captured with the unmodified projection would sample
/// vertically flipped. The projection negates NDC `y` to store the reference's
/// bottom-up image. The capture pipeline uses the reversed front face to
/// compensate for the winding this flip reverses, exactly like the planar
/// mirror's `glFrontFace(GL_CW)`.
#[must_use]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "glam matrix products are per-element f32 arithmetic with no integer overflow or panic path"
)] // glam matrix products are per-element f32 arithmetic with no overflow or panic path
pub fn probe_projection() -> glam::Mat4 {
    let projection =
        glam::camera::rh::proj::directx::perspective(std::f32::consts::FRAC_PI_2, 1.0, 0.1, 100.0);
    projection * glam::Mat4::from_scale(glam::Vec3::new(1.0, -1.0, 1.0))
}

/// The wgpu-clip view-projection of one probe face.
#[must_use]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "glam vector/matrix arithmetic is per-element f32 with no integer overflow or panic path"
)] // glam vector/matrix arithmetic is per-element f32 with no overflow or panic path
pub fn probe_face_view_projection(eye: [f32; 3], face: usize) -> glam::Mat4 {
    let Some(direction) = CUBE_FACE_DIRECTIONS.get(face) else {
        return glam::Mat4::IDENTITY;
    };
    let Some(up) = CUBE_FACE_UPS.get(face) else {
        return glam::Mat4::IDENTITY;
    };
    let eye_point = glam::Vec3::from_array(eye);
    let dir = glam::Vec3::from_array(*direction);
    let up_vector = glam::Vec3::from_array(*up);
    let view = glam::camera::rh::view::look_at_mat4(eye_point, eye_point + dir, up_vector);
    probe_projection() * view
}

/// The mirrored wgpu-clip view-projection of the active planar plane.
///
/// The reference's `mvp * mirror(normal, offset)` for a world-space mirror
/// plane `dot(normal, p) + offset == 0`. The matrix is the corrected one the
/// main pass uses: the clip correction commutes with the mirror (it only
/// touches `z` and `w`), so multiplying the corrected matrix by the mirror is
/// the corrected mirrored matrix.
#[must_use]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "one glam matrix product: per-element f32 with no integer overflow or panic path"
)] // one glam matrix product: per-element f32 with no overflow or panic path
pub fn planar_view_projection(view_projection: glam::Mat4, plane: &ReflectionPlane) -> glam::Mat4 {
    view_projection * mirror_matrix(plane.normal, plane.offset)
}

/// One capture's render frame: the wgpu clip-space matrix plus the frustum and
/// eye the culling and sheen need.
#[derive(Clone, Copy, Debug)]
pub struct CaptureFrame {
    /// Clip-space view-projection (wgpu depth range).
    pub view_projection: glam::Mat4,
    /// Frustum extracted in the wgpu depth convention.
    pub frustum: Frustum,
    /// World-space eye; the probe position or the mirrored camera.
    pub eye: glam::Vec3,
    /// Keeps geometry on the real camera's side of the mirror; zero for probes.
    pub clip_plane: [f32; 4],
}

impl CaptureFrame {
    /// Reflect both camera spaces together before preparing visibility.
    #[must_use]
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Negating a validated finite floating-point plane has no overflow or panic path"
    )]
    pub fn planar(frame: &super::world::WorldFrame, plane: &ReflectionPlane) -> Self {
        let mut capture = Self::new(
            planar_view_projection(frame.view_projection, plane),
            glam::Vec3::from_array(crate::engine::render::common::reflections::mirror_point(
                plane.normal,
                plane.offset,
                frame.eye.to_array(),
            )),
        );
        let half_space = glam::Vec4::new(
            plane.normal[0],
            plane.normal[1],
            plane.normal[2],
            plane.offset,
        );
        capture.clip_plane = if plane.distance(frame.eye.to_array()) < 0.0 {
            -half_space
        } else {
            half_space
        }
        .to_array();
        capture
    }

    /// Builds a capture frame from a wgpu-clip view-projection and eye.
    #[must_use]
    pub fn new(view_projection: glam::Mat4, eye: glam::Vec3) -> Self {
        let frustum = Frustum::from_view_projection(&view_projection, DepthRange::ZeroToOne);
        Self {
            view_projection,
            frustum,
            eye,
            clip_plane: [0.0; 4],
        }
    }

    /// The world frame this capture's draws run under.
    #[must_use]
    pub const fn world_frame(self) -> super::world::WorldFrame {
        super::world::WorldFrame {
            view_projection: self.view_projection,
            frustum: self.frustum,
            eye: self.eye,
            occlusion: crate::engine::render::common::occlusion::OcclusionView::EMPTY,
            clip_plane: [0.0; 4],
        }
    }
}

pub use crate::engine::lighting::reflections::probe_capture_position;

/// Last complete filtered cube for one world-space anchor.
pub struct ProbeCube {
    texture: wgpu::Texture,
    /// The sampling view, dimensioned `Cube`, over every mip level.
    view: wgpu::TextureView,
    /// World position the probe sees from.
    pub position: [f32; 3],
    /// Base face edge, in texels.
    pub face_size: u32,
    /// Mip levels the colour texture carries.
    pub mip_levels: u32,
}

impl ProbeCube {
    /// Creates the persistent sampleable mip chain.
    #[must_use]
    pub fn create(
        device: &wgpu::Device,
        position: [f32; 3],
        face_size: u32,
        mip_levels: u32,
    ) -> Self {
        let resident_face_size = face_size.max(1);
        let max_levels = resident_face_size.ilog2().saturating_add(1);
        let resident_mip_levels = mip_levels.clamp(1, max_levels);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-wgpu-probe"),
            size: wgpu::Extent3d {
                width: resident_face_size,
                height: resident_face_size,
                depth_or_array_layers: 6,
            },
            mip_level_count: resident_mip_levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: REFLECTION_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("places-wgpu-probe-view"),
            dimension: Some(wgpu::TextureViewDimension::Cube),
            ..wgpu::TextureViewDescriptor::default()
        });
        Self {
            texture,
            view,
            position,
            face_size: resident_face_size,
            mip_levels: resident_mip_levels,
        }
    }

    /// The cube sampling view.
    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Backing storage for fresh faces and their filtered mip chain.
    #[must_use]
    pub const fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }
}

/// The image and projection must be retired or replaced together.
pub struct PlanarTarget {
    pub(super) pool: Option<PoolCapture>,
    pub(super) paths: Option<receivers::Receivers>,
    /// Kept for ownership; the view references it.
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// Kept for ownership; the view references it.
    _depth_texture: wgpu::Texture,
    depth_view: wgpu::TextureView,
    /// Target size in pixels.
    pub size: DrawableSize,
}

impl PlanarTarget {
    /// Creates the planar target at `size` (each axis at least one).
    #[must_use]
    pub fn create(device: &wgpu::Device, size: DrawableSize) -> Self {
        let width = size.width.max(1);
        let height = size.height.max(1);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-wgpu-planar"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: REFLECTION_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let depth_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-wgpu-planar-depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: REFLECTION_DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            pool: None,
            _texture: texture,
            view,
            _depth_texture: depth_texture,
            depth_view,
            size: DrawableSize::new(width, height),
            paths: receivers::Receivers::new(
                device,
                DrawableSize::new(width, height),
                receivers::View::capture(device),
            ),
        }
    }

    /// The sampling view.
    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// The depth view for the capture pass.
    #[must_use]
    pub const fn depth_view(&self) -> &wgpu::TextureView {
        &self.depth_view
    }
}

/// Every reflection resource of one level.
///
/// Probes are created at level load and live until the next load; the planar
/// target is created lazily on the first frame that needs it and recreated on a
/// size change. Nothing here is created per frame.
#[derive(Default)]
pub struct ReflectionTargets {
    pub(super) paths: Option<receivers::Receivers>,
    probes: Vec<ProbeCube>,
    filter: Option<filter::Filter>,
    planar: Option<PlanarTarget>,
}

/// Persistent HDR cubes plus one reusable raw cube, one filtered chain,
/// a shared face depth target, receiver scratch and filtering uniforms.
pub(super) fn capture_bytes(
    quality: ReflectionQuality,
    points: usize,
    view: receivers::View,
) -> u64 {
    let Some(edge) = probe_face_size(quality).filter(|_| points != 0) else {
        return 0;
    };
    let levels = mip_levels_for(edge);
    let copies = u64::try_from(points.min(MAX_REFLECTION_PROBES))
        .unwrap_or(0)
        .saturating_add(1);
    let base = u64::from(edge).pow(2);
    let chain = (0..levels).fold(0_u64, |total, mip| {
        let n = edge.checked_shr(mip).unwrap_or(1).max(1);
        total.saturating_add(u64::from(n).pow(2))
    });
    chain
        .saturating_mul(copies)
        .saturating_add(base)
        .saturating_mul(6 * 8)
        .saturating_add(base.saturating_mul(4))
        .saturating_add(receivers::bytes(DrawableSize::new(edge, edge), view))
        .saturating_add(u64::from(levels).saturating_add(1).saturating_mul(16))
}

impl ReflectionTargets {
    /// Creates one cubemap per wanted probe point, up to the two-probe budget.
    ///
    /// The capture position is the reference's `point + 1.2 m Y`; the face edge
    /// follows the Reflections setting, and [`ReflectionQuality::Off`] creates
    /// no cubemaps or filter resources.
    #[must_use]
    pub fn for_quality(
        device: &wgpu::Device,
        quality: ReflectionQuality,
        probe_points: &[[f32; 3]],
        cached: &std::sync::OnceLock<wgpu::ComputePipeline>,
    ) -> Self {
        let probes = probe_face_size(quality).map_or_else(Vec::new, |face_size| {
            probe_points
                .iter()
                .take(MAX_REFLECTION_PROBES)
                .map(|point| {
                    ProbeCube::create(
                        device,
                        probe_capture_position(*point),
                        face_size,
                        mip_levels_for(face_size),
                    )
                })
                .collect()
        });
        Self {
            paths: probes.first().and_then(|p| {
                receivers::Receivers::new(
                    device,
                    DrawableSize::new(p.face_size, p.face_size),
                    receivers::View::capture(device),
                )
            }),
            filter: filter::Filter::new(device, quality, &probes, cached),
            probes,
            planar: None,
        }
    }

    pub(super) fn device_bytes(&self, view: receivers::View) -> u64 {
        self.filter.as_ref().map_or(0, |filter| {
            capture_bytes(filter.quality, self.probes.len(), view)
        })
    }

    pub(super) fn invalidate(&mut self) {
        self.set_pool_capture(None);
        if let Some(filter) = &mut self.filter {
            filter.schedule.invalidate();
        }
    }

    pub(super) const fn set_pool_capture(&mut self, capture: Option<PoolCapture>) {
        if let Some(planar) = &mut self.planar {
            planar.pool = capture;
        }
    }

    /// Keep the invalidations even when no receiver is on screen. Both
    /// anchors can contribute to a pixel and use distinct face frusta.
    pub(super) fn mark_changes(&mut self, changes: &super::lighting::probes::Motion) {
        if changes.is_empty() {
            return;
        }
        let Some(filter) = self.filter.as_mut() else {
            return;
        };
        for (index, probe) in self.probes.iter().enumerate() {
            let mut mask = 0_u8;
            for side in 0..6 {
                let matrix = probe_face_view_projection(probe.position, side);
                let frustum = Frustum::from_view_projection(&matrix, DepthRange::ZeroToOne);
                if changes.affects(|bounds| frustum.intersects_aabb(bounds)) {
                    mask |= 1 << side;
                }
            }
            filter.schedule.dirty_faces(index, mask);
        }
    }

    pub(super) fn next_face(
        &mut self,
        lighting: QualityLevel,
        nearest: Option<usize>,
        animated: bool,
        busy: bool,
    ) -> Option<Face> {
        let filter = self.filter.as_mut()?;
        filter.schedule.advance(
            filter.quality,
            lighting,
            nearest,
            self.probes.len(),
            animated,
            busy,
        )
    }

    pub(super) fn anchors(&self) -> [[f32; 4]; MAX_REFLECTION_PROBES] {
        self.filter
            .as_ref()
            .map_or([[0.0; 4]; MAX_REFLECTION_PROBES], |filter| {
                filter
                    .schedule
                    .anchors(self.probes.iter().map(|probe| probe.position))
            })
    }

    pub(super) fn face_views(
        &self,
        face: Face,
    ) -> Option<(&wgpu::TextureView, &wgpu::TextureView)> {
        let filter = self.filter.as_ref()?;
        Some((filter.faces.get(face.side)?, &filter.depth))
    }

    pub(super) fn publish(
        &self,
        job: Face,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        timer: &super::gpu_timing::GpuTimer,
    ) {
        if job.publish != 0
            && let Some(filter) = &self.filter
            && let Some(cube) = self.probes.get(job.probe)
        {
            filter.publish(job, cube, queue, encoder, timer);
        }
    }

    /// The live cubemaps.
    #[must_use]
    pub fn probes(&self) -> &[ProbeCube] {
        &self.probes
    }

    /// The planar target.
    #[must_use]
    pub const fn planar(&self) -> Option<&PlanarTarget> {
        self.planar.as_ref()
    }

    /// Drops the planar target, retiring the mirror's GPU image and depth.
    ///
    /// Called when the Reflections setting stops allowing the planar pass, so
    /// a later frame cannot sample (or capture into) a stale mirror image. The
    /// target is recreated lazily by [`Self::ensure_planar`] when the pass is
    /// allowed again.
    pub const fn take_planar(&mut self) -> Option<PlanarTarget> {
        self.planar.take()
    }

    /// Ensures the planar target exists at `size`, recreating it when the size
    /// changed. Returns true when the target was created or recreated.
    pub fn ensure_planar(&mut self, device: &wgpu::Device, size: DrawableSize) -> bool {
        if self
            .planar
            .as_ref()
            .is_some_and(|planar| planar.size == size)
        {
            return false;
        }
        self.planar = Some(PlanarTarget::create(device, size));
        true
    }
}

/// One HDR image, depth attachment and receiver scratch at the capture extent.
pub(super) fn planar_bytes(size: DrawableSize, view: receivers::View) -> u64 {
    super::postprocess::target_bytes(size, REFLECTION_FORMAT)
        .saturating_add(super::postprocess::target_bytes(
            size,
            REFLECTION_DEPTH_FORMAT,
        ))
        .saturating_add(receivers::bytes(size, view))
}

/// Linear resolution per axis. Low pools have no planar allocation.
#[must_use]
pub fn planar_size_for(render_size: DrawableSize, quality: QualityLevel) -> DrawableSize {
    let DrawableSize { width, height } = render_size;
    match quality {
        QualityLevel::Medium => DrawableSize::new(width.div_ceil(3), height.div_ceil(3)),
        QualityLevel::Ultra => DrawableSize::new(
            width.saturating_sub(width / 4),
            height.saturating_sub(height / 4),
        ),
        QualityLevel::Low | QualityLevel::High => planar_target_size(render_size),
    }
}
