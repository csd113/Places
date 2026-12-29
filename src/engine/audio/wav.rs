//! Shared PCM16 validation for the ordinary bank and level-selected resources.

pub(super) struct WavInfo {
    pub frames: usize,
    pub sample_rate: u32,
    pub channels: u16,
    pub pcm: std::ops::Range<usize>,
}

/// Validate PCM16 headers and exact decoded size before invoking the decoder.
pub(super) fn wav_info(bytes: &[u8], spatial: bool) -> Result<WavInfo, String> {
    if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("audio files must be RIFF WAV".to_owned());
    }
    let declared_bytes = usize::try_from(little_u32(bytes.get(4..8))?)
        .unwrap_or(usize::MAX)
        .saturating_add(8);
    if declared_bytes != bytes.len() {
        return Err("WAV RIFF length does not match file".to_owned());
    }
    let mut offset = 12_usize;
    let mut format = None;
    let mut data = None;
    while let Some(chunk) = bytes.get(offset..offset.saturating_add(8)) {
        let size = little_u32(chunk.get(4..8))?;
        let start = offset.saturating_add(8);
        let end = start.saturating_add(usize::try_from(size).unwrap_or(usize::MAX));
        let payload = bytes
            .get(start..end)
            .ok_or_else(|| "truncated WAV chunk".to_owned())?;
        match chunk.get(..4) {
            Some(b"fmt ") => {
                if format.is_some() {
                    return Err("duplicate WAV format".to_owned());
                }
                format = Some((
                    little_u16(payload.get(..2))?,
                    little_u16(payload.get(2..4))?,
                    little_u32(payload.get(4..8))?,
                    little_u32(payload.get(8..12))?,
                    little_u16(payload.get(12..14))?,
                    little_u16(payload.get(14..16))?,
                ));
            }
            Some(b"data") if data.replace((size, start..end)).is_some() => {
                return Err("duplicate WAV data".to_owned());
            }
            _ => {}
        }
        offset = end.saturating_add(usize::try_from(size % 2).unwrap_or_default());
    }
    if offset != bytes.len() {
        return Err("truncated WAV chunk header or padding".to_owned());
    }
    let (encoding, channels, sample_rate, byte_rate, block, bits) =
        format.ok_or_else(|| "WAV lacks format".to_owned())?;
    let (size, pcm) = data.ok_or_else(|| "WAV lacks sample data".to_owned())?;
    if encoding != 1
        || bits != 16
        || !(1..=2).contains(&channels)
        || (spatial && channels != 1)
        || !(8_000..=48_000).contains(&sample_rate)
        || block != channels.saturating_mul(2)
        || byte_rate != sample_rate.saturating_mul(u32::from(block))
        || size == 0
        || size.checked_rem(u32::from(block)) != Some(0)
    {
        return Err(
            "WAV requires PCM16, spatial mono/ambient mono or stereo, and 8–48 kHz".to_owned(),
        );
    }
    let frames = size.checked_div(u32::from(block)).unwrap_or_default();
    if frames > sample_rate.saturating_mul(120) {
        return Err("WAV exceeds 120 second clip limit".into());
    }
    Ok(WavInfo {
        frames: usize::try_from(frames).map_err(|error| error.to_string())?,
        sample_rate,
        channels,
        pcm,
    })
}

fn little_u16(bytes: Option<&[u8]>) -> Result<u16, String> {
    let array = bytes
        .and_then(|value| <[u8; 2]>::try_from(value).ok())
        .ok_or_else(|| "truncated WAV integer".to_owned())?;
    Ok(u16::from_le_bytes(array))
}
fn little_u32(bytes: Option<&[u8]>) -> Result<u32, String> {
    let array = bytes
        .and_then(|value| <[u8; 4]>::try_from(value).ok())
        .ok_or_else(|| "truncated WAV integer".to_owned())?;
    Ok(u32::from_le_bytes(array))
}
