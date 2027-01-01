//! Shader-addressable, mesh-local geometry. Offsets count 16-byte rows relative
//! to this mesh so an immutable mesh can be instanced without patching pointers.
//! The same format represents the fixed world and every rigid body's BLAS.

pub mod bodies;

use std::collections::BTreeMap;
use std::sync::Arc;

use super::{TransportAlphaSurface, TransportScene, TransportTextureAddress};
use crate::engine::materials::{AlphaMode, RawImage};

type Row = [u32; 4];

#[derive(Clone, Copy)]
pub struct Emission {
    pub color: [f32; 3],
    /// Index into the live controller state. None is continuously emissive.
    pub controller: Option<u32>,
}

pub struct Mesh {
    pub rows: Vec<Row>,
    has_blend: bool,
    _storage: crate::engine::resources::Reservation,
}

impl Mesh {
    pub fn bytes(&self) -> u64 {
        u64::try_from(self.rows.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(ROW_BYTES)
    }
}

const ROW_BYTES: u64 = 16;
const NODE_ROWS: usize = 2;
const FACE_ROWS: usize = 4;

fn offset(value: usize) -> Result<u32, String> {
    u32::try_from(value).map_err(|error| format!("Ray geometry offset exceeds 32 bits: {error}"))
}

const fn vector([x, y, z]: [f32; 3], tag: u32) -> Row {
    [x.to_bits(), y.to_bits(), z.to_bits(), tag]
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Finite, saturated linear channels are rounded to UNORM8 for WGSL unpack4x8unorm."
)]
fn rgb(color: [f32; 3]) -> u32 {
    let [r, g, b] = color.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    u32::from_le_bytes([r, g, b, 255])
}

fn normal(direction: [f32; 3]) -> u32 {
    rgb(direction.map(|value| value.mul_add(0.5, 0.5)))
}

struct Builder {
    has_blend: bool,
    storage: crate::engine::resources::Reservation,
    rows: Vec<Row>,
    images: BTreeMap<usize, [u32; 3]>,
    limit: usize,
}

/// Posed triangles use spare edge lanes for colour and a coverage reference.
/// Pack under finite exponents so transports through floating point buffers
/// neither flush denormals nor canonicalize NaNs. A zero reference is opaque.
pub(in crate::engine) struct PoseMaterials(Builder);

impl PoseMaterials {
    pub fn new(limit: u64) -> Result<Self, String> {
        let mut data = Builder {
            has_blend: false,
            storage: crate::engine::resources::allocation(0)?,
            rows: Vec::new(),
            images: BTreeMap::new(),
            limit: usize::try_from(limit / ROW_BYTES)
                .map_err(|e| e.to_string())?
                .min(0x4000_0000),
        };
        let _start = data.reserve(2)?;
        Ok(Self(data))
    }

    pub fn surface(
        &mut self,
        albedo: [f32; 3],
        coverage: Option<&TransportAlphaSurface>,
    ) -> Result<[f32; 2], String> {
        let color = 0x3e00_0000 | (rgb(albedo) & 0x00ff_ffff);
        let tag = self.0.coverage(coverage, None)?;
        Ok([
            f32::from_bits(color),
            if tag == 0 {
                0.0
            } else {
                f32::from_bits(0x4000_0000 | tag)
            },
        ])
    }

    pub const fn has_blend(&self) -> bool {
        self.0.has_blend
    }

    pub fn finish(self) -> Vec<Row> {
        self.0.rows
    }
}

impl Builder {
    fn reserve(&mut self, count: usize) -> Result<u32, String> {
        let _work = crate::engine::perf::workload::span("ray_rows", count);
        let first = self.rows.len();
        let end = first
            .checked_add(count)
            .filter(|&end| end <= self.limit)
            .ok_or("Ray geometry exceeds the admitted storage buffer size")?;
        self.storage.grow(count.saturating_mul(size_of::<Row>()))?;
        self.rows
            .try_reserve(count)
            .map_err(|error| format!("Ray geometry allocation failed: {error}"))?;
        self.rows.resize(end, [0; 4]);
        offset(first)
    }

    fn image(&mut self, image: &Arc<RawImage>) -> Result<[u32; 3], String> {
        let key = Arc::as_ptr(image).addr();
        if let Some(entry) = self.images.get(&key) {
            return Ok(*entry);
        }
        let pixels = image
            .width
            .checked_mul(image.height)
            .filter(|count| *count != 0)
            .and_then(|count| usize::try_from(count).ok())
            .ok_or("Ray mask extent overflow")?;
        if pixels.checked_mul(4) != Some(image.rgba.len()) {
            return Err("Ray mask data does not match its dimensions".into());
        }
        let first = self.rows.len();
        let start = self.reserve(pixels.div_ceil(16))?;
        let dest = self.rows.get_mut(first..).ok_or("Invalid ray mask range")?;
        // Alpha is numeric data, independent of the colour sheet transfer function.
        for (row, texels) in dest.iter_mut().zip(image.rgba.chunks(64)) {
            for (word, group) in row.iter_mut().zip(texels.chunks(16)) {
                let mut alpha = [0_u8; 4];
                for (value, pixel) in alpha.iter_mut().zip(group.as_chunks::<4>().0) {
                    *value = pixel[3];
                }
                *word = u32::from_le_bytes(alpha);
            }
        }
        let record = [start, image.width, image.height];
        let _previous = self.images.insert(key, record);
        Ok(record)
    }

    /// Zero is opaque and one is a water surface. Other values address
    /// coverage data followed by optional emission. Only MASK and BLEND need
    /// original UVs, per-vertex alpha and full resolution image data.
    fn coverage(
        &mut self,
        alpha: Option<&TransportAlphaSurface>,
        emission: Option<Emission>,
    ) -> Result<u32, String> {
        if alpha.is_none() && emission.is_none() {
            return Ok(0);
        }
        let [image, width, height] = alpha
            .and_then(|a| a.image.as_ref())
            .map(|img| self.image(img))
            .transpose()?
            .unwrap_or_default();
        let base = self.rows.len();
        let address = self.reserve(if emission.is_some() { 5 } else { 4 })?;
        let [header, uv, params, opacity, rest @ ..] = self
            .rows
            .get_mut(base..)
            .ok_or("Invalid ray surface address")?
        else {
            return Err("Incomplete ray surface".into());
        };
        let mut flags = 0_u32;
        if let Some(surface) = alpha {
            flags = match surface.alpha.mode {
                AlphaMode::Opaque => 0,
                AlphaMode::Cutout => 1,
                AlphaMode::Blend => {
                    self.has_blend = true;
                    2
                }
            };
            if surface.address == TransportTextureAddress::Repeat {
                flags |= 4;
            }
            let [[u0, v0], [u1, v1], [u2, v2]] = surface.uv;
            *uv = [u0, v0, u1, v1].map(f32::to_bits);
            *params = [u2, v2, surface.alpha.opacity, surface.alpha.cutoff].map(f32::to_bits);
            *opacity = vector(surface.vertex_alpha, 0);
        }
        if let Some(surface) = emission {
            flags |= 8;
            let radiance = rest.first_mut().ok_or("Missing ray emission row")?;
            *radiance = vector(surface.color, surface.controller.unwrap_or(u32::MAX));
        }
        *header = [image, width, height, flags];
        Ok(address)
    }
}

impl TransportScene {
    #[must_use]
    pub fn with_emissions(mut self, emissions: BTreeMap<u32, Emission>) -> Self {
        self.emissions = emissions;
        self
    }

    /// Compact stackless traversal. Interior nodes point past the subtree on
    /// a miss. A leaf is its own successor's predecessor. Every branch advances.
    ///
    /// # Errors
    /// Returns an error if a face or its material is invalid, or if the encoded
    /// mesh would exceed the supplied device storage limit.
    pub fn trace_mesh(&self, limit_bytes: u64) -> Result<Mesh, String> {
        let limit = usize::try_from((limit_bytes / ROW_BYTES).min(u64::from(u32::MAX)))
            .map_err(|error| format!("Ray storage limit overflow: {error}"))?;
        let mut builder = Builder {
            has_blend: false,
            storage: crate::engine::resources::allocation(0)?,
            rows: Vec::new(),
            images: BTreeMap::new(),
            limit,
        };
        let node_count = self.ray_nodes.len();
        let first = node_count
            .checked_mul(NODE_ROWS)
            .and_then(|n| n.checked_add(1))
            .ok_or("Ray node table overflow")?;
        let size = self
            .ray_triangles
            .len()
            .checked_mul(FACE_ROWS)
            .and_then(|count| first.checked_add(count))
            .ok_or("Ray primitive table overflow")?;
        let _base = builder.reserve(size)?;
        self.pack_nodes(builder.rows.get_mut(1..first).ok_or("Invalid node table")?)?;
        for (index, ray) in self.ray_triangles.iter().enumerate() {
            if index.is_multiple_of(4096) {
                crate::engine::resources::checkpoint()?;
            }
            let id = usize::try_from(ray.surface).map_err(|error| error.to_string())?;
            let face = self.triangles.get(id).ok_or("Missing ray surface")?;
            let material = self.surface_materials.get(id).copied().unwrap_or(0);
            let coverage = builder.coverage(
                self.surface_alpha.get(id).and_then(Option::as_ref),
                self.emissions.get(&material).copied(),
            )?;
            let start = index.saturating_mul(FACE_ROWS).saturating_add(first);
            let dest = builder
                .rows
                .get_mut(start..start.saturating_add(FACE_ROWS))
                .ok_or("Invalid ray primitive range")?;
            let [a, b, c] = ray.corners;
            let edge = |p: [f32; 3]| [p[0] - a[0], p[1] - a[1], p[2] - a[2]];
            let [na, nb, nc] = face.shading_normals.map(normal);
            dest.copy_from_slice(&[
                vector(a, coverage),
                vector(edge(b), ray.surface),
                vector(edge(c), material),
                [na, nb, nc, rgb(face.albedo)],
            ]);
        }
        let end = offset(builder.rows.len())?;
        let header = builder
            .rows
            .first_mut()
            .ok_or("Missing trace scene header")?;
        *header = [
            offset(node_count)?,
            offset(first)?,
            offset(self.ray_triangles.len())?,
            end,
        ];
        Ok(Mesh {
            rows: builder.rows,
            has_blend: builder.has_blend,
            _storage: builder.storage,
        })
    }

    fn pack_nodes(&self, rows: &mut [Row]) -> Result<(), String> {
        let mut pending = Vec::new();
        if !self.ray_nodes.is_empty() {
            pending.push((0_u32, offset(self.ray_nodes.len())?));
        }
        for (i, (node, pair)) in self
            .ray_nodes
            .iter()
            .zip(rows.as_chunks_mut::<2>().0)
            .enumerate()
        {
            let (expected, escape) = pending.pop().ok_or("Ray tree ended early")?;
            if expected != offset(i)? || escape <= expected {
                return Err("Invalid ray tree preorder".into());
            }
            let target = if node.count == 0 {
                if node.first != expected.saturating_add(1)
                    || node.right <= node.first
                    || node.right >= escape
                {
                    return Err("Invalid ray tree child".into());
                }
                pending.push((node.right, escape));
                pending.push((node.first, node.right));
                escape
            } else {
                if node
                    .first
                    .checked_add(node.count)
                    .is_none_or(|end| end > offset(self.ray_triangles.len()).unwrap_or(0))
                {
                    return Err("Invalid ray leaf range".into());
                }
                node.first
            };
            *pair = [vector(node.min, node.count), vector(node.max, target)];
        }
        if !pending.is_empty() {
            return Err("Incomplete ray tree".into());
        }
        Ok(())
    }
}
