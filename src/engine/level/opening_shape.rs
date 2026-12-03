//! An arch contour shared by visible facets and indexed collision/occlusion.

use serde::{Deserialize, Serialize};

/// Profile of a passage or wall opening. The floor arch is an ellipse whose
/// spring line is exactly at the floor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpeningShape {
    #[default]
    Rectangle,
    Arch,
    FloorArch,
}

const FACET_ERROR_M: f32 = 0.006;
const CONTACT_SLICE_ERROR_M: f32 = 0.006;
const MAX_HALF_FACETS: u16 = 24;
const MAX_SLICES_PER_FACET: u16 = 32;

#[derive(Clone, Copy)]
pub struct OpeningFacet {
    pub span: [f32; 2],
    pub height: [f32; 2],
}

impl OpeningFacet {
    #[must_use]
    pub(crate) fn height_at(self, at: f32) -> f32 {
        interpolate(self.span, self.height, at)
    }
}

pub(super) fn interpolate([start, end]: [f32; 2], [low, high]: [f32; 2], at: f32) -> f32 {
    (high - low).mul_add(((at - start) / (end - start)).clamp(0.0, 1.0), low)
}

impl OpeningShape {
    #[must_use]
    pub(crate) const fn is_arch(self) -> bool {
        matches!(self, Self::Arch | Self::FloorArch)
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde requires a borrowed field for skip_serializing_if"
    )]
    pub(super) const fn is_rectangle(&self) -> bool {
        !self.is_arch()
    }

    /// Equal-angle facets, bounded by the sagitta of the ellipse's larger
    /// radius. The exact endpoints and crown also close the floor and jambs.
    pub(crate) fn facets(self, start: f32, width: f32, height: f32) -> Vec<OpeningFacet> {
        if !self.is_arch() || !width.is_finite() || width <= 0.0 {
            return Vec::new();
        }
        let half_width = width * 0.5;
        let end = start + width;
        let centre = f32::midpoint(start, end);
        let rise = if self == Self::FloorArch {
            height
        } else {
            half_width.min(height * 0.5)
        };
        let spring = height - rise;
        let radius = half_width.max(rise);
        let half_count = (4..=MAX_HALF_FACETS)
            .find(|&count| {
                let half_angle = std::f32::consts::FRAC_PI_4 / f32::from(count);
                radius * (1.0 - half_angle.cos()) <= FACET_ERROR_M
            })
            .unwrap_or(MAX_HALF_FACETS);
        let count = half_count.saturating_mul(2);
        let angle_step = std::f32::consts::PI / f32::from(count);
        let point = |index: u16| {
            if index == 0 {
                [start, spring]
            } else if index == half_count {
                [centre, height]
            } else if index == count {
                [end, spring]
            } else {
                let (sin, cos) = (f32::from(index) * angle_step).sin_cos();
                [
                    (-half_width).mul_add(cos, centre),
                    rise.mul_add(sin, spring),
                ]
            }
        };
        (0..count)
            .map(|index| {
                let [x0, y0] = point(index);
                let [x1, y1] = point(index.saturating_add(1));
                OpeningFacet {
                    span: [x0, x1],
                    height: [y0, y1],
                }
            })
            .collect()
    }

    /// The collision and visibility indices use boxes. Inscribe each cut
    /// into the same flat facet in short spans, keeping the approximation
    /// conservative with a small error along at least one axis.
    pub(super) fn collision_bands(self, start: f32, width: f32, height: f32) -> Vec<OpeningFacet> {
        self.facets(start, width, height)
            .into_iter()
            .flat_map(|facet| {
                let [facet_start, facet_end] = facet.span;
                let [bottom, top] = facet.height;
                let length = facet_end - facet_start;
                let error = length.min((top - bottom).abs());
                let count = (1..=MAX_SLICES_PER_FACET)
                    .find(|&count| error <= CONTACT_SLICE_ERROR_M * f32::from(count))
                    .unwrap_or(MAX_SLICES_PER_FACET);
                let count_float = f32::from(count);
                (0..count).map(move |index| {
                    let x0 = length.mul_add(f32::from(index) / count_float, facet_start);
                    let next = index.saturating_add(1);
                    let x1 = if next == count {
                        facet_end
                    } else {
                        length.mul_add(f32::from(next) / count_float, facet_start)
                    };
                    let low = facet.height_at(x0).min(facet.height_at(x1));
                    OpeningFacet {
                        span: [x0, x1],
                        height: [low, low],
                    }
                })
            })
            .collect()
    }
}

pub(super) fn facet_at(facets: &[OpeningFacet], at: f32) -> Option<OpeningFacet> {
    let first_right = facets.partition_point(|facet| facet.span[1] < at);
    facets.get(first_right).or_else(|| facets.last()).copied()
}
