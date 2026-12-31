//! Spare GPU memory for shadow masks and unchanged opaque probe samples.
//! A mask certifies only fully lit or dark taps. Waves, material normals,
//! caustics and highlights are evaluated at the current fragment every frame.
use super::super::{compute, lighting_visibility::StaticVisibility};
use super::receivers::Receivers;
use wgpu::BindingResource::{Sampler, TextureView};

// Match ShadowRecord and the interleaved row schedule in shadow_classify.
pub const RECORD_BYTES: u64 = 32;
const STRIPES: u32 = 16;
const TILE: u32 = 4;
const EDGE: u32 = 8;

pub(super) fn pipeline(device: &wgpu::Device) -> wgpu::ComputePipeline {
    compute::pipeline(
        device,
        "classify-shadows",
        concat!(
            include_str!("lights.wgsl"),
            include_str!("../../../lighting/cabin.wgsl"),
            include_str!("../../../lighting/probe_grid.wgsl"),
            include_str!("emitter.wgsl"),
            include_str!("shadow_blockers.wgsl"),
            include_str!("shadow_memo.wgsl"),
            include_str!("shadow_classify.wgsl")
        ),
    )
}

#[derive(Clone, Copy, PartialEq)]
struct Key {
    projection: glam::Mat4,
    lamps: u32,
    plane: Option<usize>,
}

#[derive(Default)]
pub struct History {
    key: Option<Key>,
    age: u32,
    pub(super) spatial: bool,
    eye: Option<wgpu::Buffer>,
    mirror: Option<wgpu::Buffer>,
    // Keep the binding stable while moving. The probe scheduler gates
    // reuse separately because even an unchanged eye can see a new field.
    pub(super) diffuse: Option<super::receivers::DiffuseHistory>,
}

impl History {
    pub fn bytes(&self) -> u64 {
        self.eye
            .as_ref()
            .map_or(0, wgpu::Buffer::size)
            .saturating_add(self.mirror.as_ref().map_or(0, wgpu::Buffer::size))
            .saturating_add(
                self.diffuse
                    .as_ref()
                    .map_or(0, |history| history.buffer.size()),
            )
    }

    // Motion suspends temporal reuse. The local-light path can still
    // classify a fresh grid for the current view in the same storage.
    pub fn begin(&mut self, projection: glam::Mat4, lamps: u32, plane: Option<usize>) -> bool {
        let key = Key {
            projection,
            lamps,
            plane,
        };
        let previous = self.key.replace(key);
        let valid = (1..=0x1fff_ffff).contains(&lamps);
        let stable = previous == Some(key) && valid;
        self.age = if stable {
            self.age.saturating_add(1)
        } else {
            0
        };
        // A camera already in motion can use the eye buffer on its first frame.
        (self.age == 1 || (previous.is_none() && valid))
            && (self.eye.is_none() || (plane.is_some() && self.mirror.is_none()))
    }

    // Acquire only spare capacity once the mandatory scene targets fit.
    // A larger target or a low budget keeps the full live shadow path.
    pub fn reserve(
        &mut self,
        device: &wgpu::Device,
        eye: Option<&Receivers>,
        mirror: Option<&Receivers>,
        mut spare: u64,
        water: bool,
    ) {
        let limits = device.limits();
        // These optional bindings can use the limits negotiated for this
        // device. The mandatory attachment plan has already been admitted.
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        for (slot, view, layers) in [(&mut self.eye, eye, 2), (&mut self.mirror, mirror, 1)] {
            let Some(paths) = view else { continue };
            if slot.is_some() {
                continue;
            }
            let bytes = u64::from(paths.size.width)
                .saturating_mul(u64::from(paths.size.height))
                .saturating_mul(RECORD_BYTES)
                .saturating_mul(layers);
            if bytes <= spare.min(limit) {
                *slot = Some(device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("receiver-shadow-history"),
                    size: bytes,
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                }));
                spare = spare.saturating_sub(bytes);
            }
        }
        if self.diffuse.is_none() {
            self.diffuse = eye.and_then(|paths| {
                super::receivers::diffuse_history(device, paths, spare, water, mirror)
            });
        }
    }

    pub fn eye(&self) -> Option<&wgpu::Buffer> {
        self.eye.as_ref().filter(|_| self.age != 0 || self.spatial)
    }

    pub const fn set_spatial(&mut self, spatial: bool) {
        self.spatial = spatial;
    }

    pub fn mirror(&self) -> Option<&wgpu::Buffer> {
        self.mirror.as_ref().filter(|_| self.age != 0)
    }

    pub const fn filling(&self) -> bool {
        self.age > 0 && self.age <= STRIPES
    }
}

pub fn classify(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    scene: &StaticVisibility,
    paths: &Receivers,
    buffer: &wgpu::Buffer,
    spatial: bool,
) {
    let binding = compute::group(
        device,
        pipeline,
        [
            TextureView(&paths.input),
            TextureView(&paths.normals),
            scene.live.volume.info.as_entire_binding(),
            scene.live.lights.as_entire_binding(),
            TextureView(&scene.live.depth),
            Sampler(&scene.live.volume.sampler),
            buffer.as_entire_binding(),
            scene.live.clusters.as_entire_binding(),
            scene.live.cluster_camera.as_entire_binding(),
        ],
    );
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: Some("receiver-shadow-classification"),
        timestamp_writes: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, &binding, &[]);
    let (cols, rows) = if spatial { (TILE, TILE) } else { (1, STRIPES) };
    pass.dispatch_workgroups(
        paths.size.width.div_ceil(cols).div_ceil(EDGE),
        paths.size.height.div_ceil(rows).div_ceil(EDGE),
        1,
    );
}
