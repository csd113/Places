//! Physical allocations made for an admitted lighting profile. The current
//! world stays alive until every replacement buffer and target is valid.

use super::entities::{INPUT_BYTES, OUTPUT_BYTES, SHAPE_BYTES};
use super::{Cabin, Grid, HEADER, Header, LIGHT_BYTES, Sources, probes};
use crate::engine::level::LevelDef;
use crate::engine::lighting::{
    indirect::{Coverage, Profile},
    shadows::Budget,
};
use crate::engine::quality::QualityLevel;

#[derive(Clone, Copy)]
pub struct Plan {
    pub(super) quality: QualityLevel,
    pub(super) coverage: Coverage,
    pub(super) grid: Grid,
    pub(super) shadows: Budget,
    pub(super) light_bytes: u64,
    pub(super) masks: u64,
    pub(super) volume_bytes: u64,
    pub(super) header: Header,
    pub(super) capacity: usize,
    pub(super) fixed_locals: u32,
    pub(super) limit: u64,
    /// Fixed world and alpha/emission tables can be shared by multiple presets.
    pub geometry: u64,
    pub targets: u64,
    pub staging: u64,
}

fn pixels([width, height]: [u32; 2]) -> u64 {
    u64::from(width).saturating_mul(u64::from(height))
}

impl Plan {
    pub fn new(
        limits: &wgpu::Limits,
        quality: QualityLevel,
        level: &LevelDef,
        sources: &Sources,
        geometry: u64,
    ) -> Result<Self, String> {
        let cabins = level
            .elevators
            .iter()
            .map(|lift| lift.stops.iter().filter(|stop| stop.is_landing()).count())
            .try_fold(0_usize, usize::checked_add)
            .ok_or("Elevator light count overflow")?;
        Self::for_sources(
            limits,
            quality,
            sources,
            geometry,
            cabins,
            Coverage::new(level),
        )
    }

    fn for_sources(
        limits: &wgpu::Limits,
        quality: QualityLevel,
        sources: &Sources,
        geometry: u64,
        cabins: usize,
        coverage: Coverage,
    ) -> Result<Self, String> {
        let (local, fixed) = sources.installed_counts();
        // Every live actor may own a glow, plus the cabin practicals and both beams.
        let capacity = crate::engine::render::MAX_CHARACTERS
            .checked_add(cabins)
            .and_then(|n| n.checked_add(2))
            .ok_or("Attachment capacity overflow")?;
        let reserved = u32::try_from(fixed.saturating_add(capacity))
            .map_err(|error| format!("Too many live light sources: {error}"))?;
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        let grid = Grid::new(quality, local.saturating_add(capacity), limit)?;
        let shadows = Budget::new(
            quality,
            fixed.saturating_add(cabins).saturating_add(2),
            limits.max_texture_array_layers,
        );
        let light_bytes = u64::from(reserved)
            .saturating_mul(LIGHT_BYTES)
            .saturating_add(HEADER);
        let masks = probes::REGION
            .into_iter()
            .fold(u64::from(grid.words) * 4, |a, b| {
                a.saturating_mul(u64::from(b))
            });
        let jobs = probes::job_bytes();
        let layers = u64::from(shadows.layers());
        let cameras = camera_bytes(limits, layers)?;
        let profile = Profile::new(quality, coverage);
        let pool = profile.texture_size();
        let [near, far] = profile.cells();
        let first_view = u64::from(near.saturating_add(far)).saturating_mul(16);
        let largest = geometry
            .max(OUTPUT_BYTES)
            .max(masks)
            .max(light_bytes)
            .max(grid.bytes)
            .max(probes::INTERSECTION_BYTES);
        if largest > limit {
            return Err(format!(
                "Lighting requires a {largest} byte storage binding, device limit {limit}"
            ));
        }
        if shadows.layers() > limits.max_texture_array_layers
            || pool
                .into_iter()
                .chain(probes::SCRATCH)
                .chain([shadows.edge])
                .any(|extent| extent > limits.max_texture_dimension_2d)
            // Up to eight trace groups for each of the 512 update slots.
            || grid.words.max(grid.cells.div_ceil(64)).max(8 * 512)
                > limits.max_compute_workgroups_per_dimension
            || first_view.max(SHAPE_BYTES) > limits.max_buffer_size
            || cameras > limits.max_buffer_size
            || jobs > limits.max_uniform_buffer_binding_size
        {
            return Err("Lighting textures, dispatch or uniforms exceed the device limits".into());
        }
        let depth = shadows.depth_bytes();
        let volume_bytes = pixels(pool).saturating_mul(8).saturating_add(jobs);
        // Uniform for the cluster view plus all persistent tables and scratch.
        let targets = [
            64,
            cameras,
            depth,
            light_bytes,
            grid.bytes,
            masks,
            volume_bytes,
            INPUT_BYTES.saturating_add(OUTPUT_BYTES),
            pixels(probes::SCRATCH).saturating_mul(8),
            probes::INTERSECTION_BYTES,
        ]
        .into_iter()
        .fold(0_u64, u64::saturating_add);
        // Camera, controller and job uploads may overlap two in-flight frames.
        let staging = [3 * 64_u64, cameras, light_bytes, jobs, INPUT_BYTES]
            .into_iter()
            .fold(0_u64, u64::saturating_add)
            .saturating_mul(2)
            .saturating_add(first_view);
        let [x, y, z] = grid.dimensions;
        let mut header = Header {
            grid: [x, y, z, 0],
            counts: [0, 0, shadows.edge, Budget::filter_taps(quality)],
            cabin: Cabin::profile(),
        };
        let _initialized = header.sync_sources(sources)?;
        Ok(Self {
            quality,
            coverage,
            grid,
            shadows,
            light_bytes,
            masks,
            volume_bytes,
            header,
            capacity,
            fixed_locals: u32::try_from(local).map_err(|e| e.to_string())?,
            limit,
            geometry,
            targets,
            staging,
        })
    }

    pub const fn resident(self) -> u64 {
        self.targets
            .saturating_add(self.geometry)
            .saturating_add(self.staging)
    }
}

fn camera_bytes(limits: &wgpu::Limits, layers: u64) -> Result<u64, String> {
    let stride = u64::from(super::shadows::CAMERA_STRIDE);
    let cameras = layers.saturating_mul(stride);
    if !stride.is_multiple_of(u64::from(limits.min_uniform_buffer_offset_alignment))
        || cameras > u64::from(u32::MAX)
    {
        return Err("Shadow cameras exceed the dynamic uniform limits".into());
    }
    Ok(cameras)
}
