//! Physical allocations made for an admitted lighting profile. The current
//! world stays alive until every replacement buffer and target is valid.

use super::{Cabin, Grid, HEADER, Header, LIGHT_BYTES, Sources, probes};
use crate::engine::level::LevelDef;
use crate::engine::lighting::{indirect::Profile, shadows::Budget};
use crate::engine::quality::QualityLevel;

#[derive(Clone, Copy)]
pub struct Plan {
    pub(super) quality: QualityLevel,
    pub(super) grid: Grid,
    pub(super) shadows: Budget,
    pub(super) light_bytes: u64,
    pub(super) masks: u64,
    pub(super) header: Header,
    pub(super) capacity: usize,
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
        Self::for_sources(limits, quality, sources, geometry, cabins)
    }

    pub(in crate::engine::render::wgpu) fn for_sources(
        limits: &wgpu::Limits,
        quality: QualityLevel,
        sources: &Sources,
        geometry: u64,
        cabins: usize,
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
        let shadows = Budget::new(quality, fixed.saturating_add(cabins).saturating_add(2));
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
        let cameras = layers.saturating_mul(super::super::world::CAMERA_UNIFORM_SIZE);
        let pool = Profile::new(quality).texture_size();
        let largest = [geometry, masks, light_bytes, grid.bytes]
            .into_iter()
            .max()
            .unwrap_or(0);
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
            || grid.words.max(grid.cells.div_ceil(64)).max(512)
                > limits.max_compute_workgroups_per_dimension
            || cameras > limits.max_buffer_size
            || jobs > limits.max_uniform_buffer_binding_size
        {
            return Err("Lighting textures, dispatch or uniforms exceed the device limits".into());
        }
        let depth = shadows.depth_bytes();
        let probes = pixels(pool)
            .saturating_add(pixels(probes::SCRATCH))
            .saturating_mul(8);
        // Uniform for the cluster view plus all persistent tables and scratch.
        let targets = [
            64,
            cameras,
            depth,
            light_bytes,
            grid.bytes,
            masks,
            probes,
            jobs,
        ]
        .into_iter()
        .fold(0_u64, u64::saturating_add);
        // Camera, controller and job uploads may overlap two in-flight frames.
        let staging = [3 * 64_u64, cameras, light_bytes, jobs]
            .into_iter()
            .fold(0_u64, u64::saturating_add)
            .saturating_mul(2);
        let [x, y, z] = grid.dimensions;
        let mut header = Header {
            grid: [x, y, z, 1],
            counts: [0, 0, shadows.edge, Budget::filter_taps(quality)],
            cabin: Cabin::profile(),
        };
        let _initialized = header.sync_sources(sources)?;
        Ok(Self {
            quality,
            grid,
            shadows,
            light_bytes,
            masks,
            header,
            capacity,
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
