//! Quality policy for local ambient detail and screen-visible specular rays.

use crate::engine::quality::{QualityLevel, ReflectionQuality};

#[derive(Clone, Copy)]
pub struct Budget {
    pub ambient: u32,
    pub steps: u32,
    pub distance: u32,
}

impl Budget {
    pub const fn new(quality: QualityLevel, reflections: ReflectionQuality) -> Self {
        let ambient = match quality {
            QualityLevel::Low => 3,
            QualityLevel::Medium => 4,
            QualityLevel::High => 6,
            QualityLevel::Ultra => 16,
        };
        let (steps, distance) = match reflections {
            ReflectionQuality::Off => (0, 0),
            ReflectionQuality::Simple => (5, 3),
            ReflectionQuality::Medium => (10, 6),
            ReflectionQuality::Full if matches!(quality, QualityLevel::Ultra) => (18, 12),
            ReflectionQuality::Full => (12, 12),
        };
        Self {
            ambient,
            steps,
            distance,
        }
    }
}
