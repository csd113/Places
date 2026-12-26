//! Screen tiles and logarithmic depth cells. Each cell owns a complete
//! bitset, so overlapping lights cannot contend for or overflow a list.

use crate::engine::quality::QualityLevel;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    pub dimensions: [u32; 3],
    pub words: u32,
    pub cells: u32,
    pub bytes: u64,
}

impl Grid {
    pub fn new(quality: QualityLevel, local_count: usize, limit: u64) -> Result<Self, String> {
        let dimensions: [u32; 3] = match quality {
            QualityLevel::Low => [16, 9, 12],
            QualityLevel::Medium => [24, 14, 16],
            QualityLevel::High => [32, 18, 20],
            QualityLevel::Ultra => [48, 27, 24],
        };
        let words = u32::try_from(local_count)
            .map_err(|error| format!("Too many lights for 32-bit source indices: {error}"))?
            .div_ceil(32)
            .max(1);
        let cells = dimensions
            .into_iter()
            .try_fold(1_u32, u32::checked_mul)
            .ok_or("Lighting cluster count overflow")?;
        let bytes = u64::from(
            cells
                .checked_mul(words)
                .ok_or("Lighting cluster indices overflow")?,
        ) * 4;
        if bytes > limit {
            return Err(format!(
                "{local_count} lights need {bytes} bytes of cluster storage, exceeding the device limit of {limit}"
            ));
        }
        Ok(Self {
            dimensions,
            words,
            cells,
            bytes,
        })
    }
}
