//! Water volume lookup, mask and live presentation controls. The clustered
//! light evaluator supplies current visibility and radiance at each receiver.

use crate::engine::lighting::caustics_controls::{self, WaterUpdate};

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use super::texture::{GpuTexture, TextureCache, TextureKey, TextureSemantic, TextureWrap};
use crate::engine::level::{CausticsDef, LevelDef, WaterVolume, WaterVolumes};
use crate::engine::quality::{TextureClass, TextureQuality};
use crate::engine::spatial::Aabb;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Node {
    pub min: [f32; 4],
    pub max: [f32; 4],
    /// Escape index, greatest authored priority, leaf priority, reserved.
    pub meta: [u32; 4],
    /// Linear water tint RGB and animation speed.
    pub tint_speed: [f32; 4],
    /// Focus strength, animation phase offset, attenuation per metre and opacity.
    pub params: [f32; 4],
    /// Ripple speed/strength, followed by physical XZ fluid velocity.
    pub motion: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Header {
    seconds: f32,
    count: u32,
    mean: f32,
    water_count: u32,
}

const _: [(); 96] = [(); std::mem::size_of::<Node>()];
const _: [(); 16] = [(); std::mem::size_of::<Header>()];
/// Header plus one storage-array element, shared by every pipeline layout.
pub const MIN_BUFFER_BYTES: u64 = 16_u64.saturating_add(super::buffer_element_bytes::<Node>());

fn leaf(volume: &WaterVolume, index: usize, controls: CausticsDef) -> Node {
    let priority = u32::try_from(index).unwrap_or(0).saturating_add(1);
    Node {
        min: [
            volume.x0,
            volume.bottom_y - 0.005,
            volume.z0,
            volume.surface_y,
        ],
        max: [
            volume.x1,
            volume.surface_y - 0.005,
            volume.z1,
            volume.radius,
        ],
        meta: [0, priority, priority, 0],
        tint_speed: [
            controls.tint[0],
            controls.tint[1],
            controls.tint[2],
            controls.speed,
        ],
        params: [controls.strength, 0.0, 0.0, 0.0],
        motion: [
            volume.motion.speed,
            volume.motion.strength,
            volume.motion.flow()[0],
            volume.motion.flow()[1],
        ],
    }
}

fn tree(leaves: &mut [Node], nodes: &mut Vec<Node>) {
    if leaves.is_empty() {
        return;
    }
    let first = nodes.len();
    let mut bounds = Aabb::EMPTY;
    let mut priority = 0;
    for node in leaves.iter() {
        bounds.expand([node.min[0], node.min[1], node.min[2]]);
        bounds.expand([node.max[0], node.max[1], node.max[2]]);
        priority = priority.max(node.meta[1]);
    }
    nodes.push(Node {
        min: [bounds.min[0], bounds.min[1], bounds.min[2], 0.0],
        max: [bounds.max[0], bounds.max[1], bounds.max[2], 0.0],
        meta: [0, priority, 0, 0],
        tint_speed: [0.0; 4],
        params: [0.0; 4],
        motion: [0.0; 4],
    });
    if let [only] = leaves {
        if let Some(node) = nodes.get_mut(first) {
            *node = *only;
        }
    } else {
        let axis = if bounds.max[0] - bounds.min[0] >= bounds.max[2] - bounds.min[2] {
            0
        } else {
            2
        };
        leaves.sort_unstable_by(|a, b| {
            let centre = |n: &Node| {
                f32::midpoint(
                    n.min.get(axis).copied().unwrap_or(0.0),
                    n.max.get(axis).copied().unwrap_or(0.0),
                )
            };
            centre(a)
                .total_cmp(&centre(b))
                .then(a.meta[1].cmp(&b.meta[1]))
        });
        let middle = leaves.len() / 2;
        let (left, right) = leaves.split_at_mut(middle);
        let greatest =
            |entries: &[Node]| entries.iter().map(|node| node.meta[1]).max().unwrap_or(0);
        if greatest(right) > greatest(left) {
            tree(right, nodes);
            tree(left, nodes);
        } else {
            tree(left, nodes);
            tree(right, nodes);
        }
    }
    let escape = u32::try_from(nodes.len()).unwrap_or(u32::MAX);
    if let Some(node) = nodes.get_mut(first) {
        node.meta[0] = escape;
    }
}

/// Cache only unambiguous static surface ownership, once per world upload.
/// Reuse the exact GPU tree builder, so hints survive its priority/spatial order.
/// Large or overlapping authored sets keep the complete fragment query.
pub fn surface_hints(level: &LevelDef) -> Vec<u16> {
    const MAX_CACHED_SURFACES: usize = 256;
    if level.water.is_empty() || level.water.len() > MAX_CACHED_SURFACES {
        return Vec::new();
    }
    let resolved = WaterVolumes::from_level(level);
    let volumes = resolved.volumes();
    if volumes.len() != level.water.len() {
        return Vec::new();
    }
    let mut leaves: Vec<_> = volumes
        .iter()
        .enumerate()
        .map(|(index, volume)| leaf(volume, index, CausticsDef::default()))
        .collect();
    let mut nodes = Vec::new();
    tree(&mut leaves, &mut nodes);
    let mut hints = vec![0; volumes.len()];
    for ((index, volume), hint) in volumes.iter().enumerate().zip(&mut hints) {
        let ambiguous = volumes.iter().enumerate().any(|(other_index, other)| {
            other_index != index
                && (other.surface_y - volume.surface_y).abs() < 0.002
                && volume.x0 < other.x1
                && volume.x1 > other.x0
                && volume.z0 < other.z1
                && volume.z1 > other.z0
        });
        if ambiguous {
            continue;
        }
        let priority = u32::try_from(index).unwrap_or(0).saturating_add(1);
        *hint = nodes
            .iter()
            .position(|node| node.meta[2] == priority)
            .and_then(|offset| u16::try_from(offset).ok())
            .and_then(|offset| offset.checked_add(1))
            .unwrap_or(0);
    }
    hints
}

/// CPU-only volume geometry. The indices are stable for all render views.
pub struct PreparedCaustics {
    nodes: Vec<Node>,
}

impl PreparedCaustics {
    #[must_use]
    pub fn prepare(level: &LevelDef) -> Option<Self> {
        let volumes = WaterVolumes::from_level(level);
        if volumes.is_empty() {
            return None;
        }
        let mut leaves: Vec<_> = volumes
            .volumes()
            .iter()
            .enumerate()
            .map(|(index, volume)| {
                let controls = level
                    .water
                    .get(index)
                    .map_or_else(CausticsDef::default, |def| def.caustics);
                let mut node = leaf(volume, index, controls);
                if let Some(source) = level.water.get(index) {
                    node.params[2] = source.attenuation_per_metre;
                    node.params[3] = source.opacity();
                }
                node
            })
            .collect();
        let mut nodes = Vec::new();
        tree(&mut leaves, &mut nodes);
        Some(Self { nodes })
    }
}

/// Shared by static, movable, animated and reflection environment bindings.
pub struct Caustics {
    pub buffer: wgpu::Buffer,
    pub texture: Arc<GpuTexture>,
    nodes: Vec<Node>,
    mean: f32,
    last_count: Option<u32>,
    last_seconds: f32,
    focus_enabled: bool,
}

impl Caustics {
    pub fn empty(device: &wgpu::Device, cache: &TextureCache) -> Self {
        Self {
            buffer: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("places-caustics-empty"),
                contents: &[0; 128],
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            }),
            texture: cache.fallback(),
            nodes: Vec::new(),
            mean: 1.0,
            last_count: None,
            last_seconds: 0.0,
            focus_enabled: true,
        }
    }

    pub fn upload_prepared(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        cache: &mut TextureCache,
        level: &LevelDef,
        quality: TextureQuality,
        prepared: Option<PreparedCaustics>,
    ) -> Self {
        let mut result = Self::empty(device, cache);
        let Some(data) = prepared.or_else(|| PreparedCaustics::prepare(level)) else {
            return result;
        };
        let disabled = std::env::var("PLACES_BENCH").is_ok_and(|value| value == "1")
            && std::env::var("PLACES_BENCH_CAUSTICS").is_ok_and(|value| value == "off");
        result.focus_enabled = !disabled;
        result.nodes = data.nodes;
        result.upload_volumes(device, queue);
        let decoded = crate::engine::assets::resolve_asset_root().and_then(|root| {
            crate::engine::materials::load_image_relative(
                &root,
                crate::engine::assets::CAUSTICS_MASK_PATH,
            )
            .ok()
        });
        let Some(image) = decoded else {
            crate::engine::logging::warn_once(
                "caustics-mask",
                "[caustics] missing mask image; effect disabled",
            );
            result.focus_enabled = false;
            result.update(queue, 0.0, || false);
            return result;
        };
        let sum: f32 = image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| f32::from(pixel[0]) / 255.0)
            .sum();
        let pixels = f32::from(u16::try_from(image.width).unwrap_or(1))
            * f32::from(u16::try_from(image.height).unwrap_or(1));
        result.mean = (sum / pixels).max(0.001);
        let key = TextureKey {
            logical: "engine:caustics_01".into(),
            semantic: TextureSemantic::DataLinear,
            class: TextureClass::EmissionMask,
            level: quality,
            wrap: TextureWrap::Repeat,
        };
        let (_, texture) = cache.get_or_upload_with_key(
            device,
            queue,
            key,
            &image,
            crate::engine::materials::TextureOrigin::Catalog,
        );
        result.texture = texture;
        result.update(queue, 0.0, || false);
        crate::engine::logging::info(format!(
            "[caustics] {} tree nodes, {} mask bytes, mean {:.6}",
            result.nodes.len(),
            result.texture.meta().resident_bytes,
            result.mean
        ));
        result
    }

    fn upload_volumes(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let byte_len = 16_u64.saturating_add(
            u64::try_from(self.nodes.len())
                .unwrap_or(0)
                .saturating_mul(super::buffer_element_bytes::<Node>()),
        );
        self.buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-caustics-volumes"),
            size: byte_len.max(MIN_BUFFER_BYTES),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&self.buffer, 16, bytemuck::cast_slice(&self.nodes));
    }

    /// Updates presentation controls for one authored water without a rebuild.
    pub fn set_water(
        &mut self,
        index: usize,
        tint: Option<[f32; 3]>,
        speed: Option<f32>,
        strength: Option<f32>,
        queue: &wgpu::Queue,
    ) -> bool {
        let priority = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
        let Some((slot, node)) = self
            .nodes
            .iter_mut()
            .enumerate()
            .find(|(_, node)| node.meta[2] == priority)
        else {
            return false;
        };
        let previous = CausticsDef {
            tint: [node.tint_speed[0], node.tint_speed[1], node.tint_speed[2]],
            speed: node.tint_speed[3],
            strength: node.params[0],
        };
        match caustics_controls::water_update(
            previous,
            node.params[1],
            self.last_seconds,
            tint,
            speed,
            strength,
        ) {
            WaterUpdate::Invalid => return false,
            WaterUpdate::Unchanged => return true,
            WaterUpdate::Changed {
                controls,
                phase_offset,
            } => {
                let [r, g, b] = controls.tint;
                node.tint_speed = [r, g, b, controls.speed];
                node.params[0] = controls.strength;
                node.params[1] = phase_offset;
            }
        }
        let offset = u64::try_from(slot)
            .unwrap_or_default()
            .saturating_mul(super::buffer_element_bytes::<Node>())
            .saturating_add(super::buffer_element_bytes::<Header>());
        queue.write_buffer(&self.buffer, offset, bytemuck::bytes_of(node));
        true
    }

    /// Keep the surface clock live; eligible sources independently gate focus.
    pub fn update(
        &mut self,
        queue: &wgpu::Queue,
        seconds: f32,
        illuminated: impl FnOnce() -> bool,
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let active = self.focus_enabled && self.has_focus_water() && illuminated();
        let count = if active {
            u32::try_from(self.nodes.len()).unwrap_or(0)
        } else {
            0
        };
        if self.last_count == Some(count) && self.last_seconds.to_bits() == seconds.to_bits() {
            return;
        }
        self.last_seconds = seconds;
        // The water clock stays live even when no eligible light is on.
        // Eligibility still gates the independent caustic receiver count.
        let header = Header {
            seconds,
            count,
            mean: self.mean,
            water_count: u32::try_from(self.nodes.len()).unwrap_or(0),
        };
        queue.write_buffer(&self.buffer, 0, bytemuck::bytes_of(&header));
        self.last_count = Some(count);
    }

    /// Keeps live source and water controls across a quality-only reupload.
    pub fn inherit_runtime_state(&mut self, previous: &Self, queue: &wgpu::Queue) {
        for node in &mut self.nodes {
            if node.meta[2] == 0 {
                continue;
            }
            if let Some(old) = previous
                .nodes
                .iter()
                .find(|old| old.meta[2] == node.meta[2])
            {
                node.tint_speed = old.tint_speed;
                node.params = old.params;
            }
        }
        if !self.nodes.is_empty() {
            queue.write_buffer(&self.buffer, 16, bytemuck::cast_slice(&self.nodes));
        }
        self.update(queue, previous.last_seconds, || {
            previous.last_count.is_some_and(|n| n > 0)
        });
    }

    fn has_focus_water(&self) -> bool {
        self.nodes.iter().any(|node| {
            let [r, g, b, _] = node.tint_speed;
            node.meta[2] > 0 && caustics_controls::water_can_focus([r, g, b], node.params[0])
        })
    }

    /// Developer evidence for bounded memory, live controls and source support.
    #[must_use]
    pub fn diagnostics(&self) -> serde_json::Value {
        let waters: Vec<_> = self
            .nodes
            .iter()
            .filter(|node| node.meta[2] > 0)
            .map(|node| {
                serde_json::json!({
                    "index": node.meta[2].saturating_sub(1),
                    "min": node.min,
                    "max": node.max,
                    "tint": &node.tint_speed[..3],
                    "speed": node.tint_speed[3],
                    "strength": node.params[0],
                    "phase_offset": node.params[1],
                    "phase": caustics_controls::phase_at(self.last_seconds, node.tint_speed[3], node.params[1]),
                })
            })
            .collect();
        serde_json::json!({
            "visibility": "live direct shadows",
            "tree_nodes": self.nodes.len(),
            "header_count": self.last_count.unwrap_or(0),
            "seconds": self.last_seconds,
            "mask_mean": self.mean,
            "waters": waters,
        })
    }
}
