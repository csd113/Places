//! Confine reads to the two installed menu files. Bound each embedded
//! bitstream before the codec can allocate a frame from its own dimensions.

use super::Medium;
use std::fs;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        Err("menu media cancelled".into())
    } else {
        Ok(())
    }
}

pub(super) fn read(kind: Medium, cancelled: &AtomicBool) -> Result<Vec<u8>, String> {
    check_cancelled(cancelled)?;
    let (name, limit, _, _) = kind.limits();
    let root = crate::engine::paths::assets()?;
    let mut path = root.to_owned();
    let failure = |error: std::io::Error| format!("cannot read {name}: {error}");
    for component in ["shared", "frontend"] {
        path.push(component);
        if !fs::symlink_metadata(&path).map_err(failure)?.is_dir() {
            return Err("menu resources require ordinary directories".into());
        }
    }
    path.push(name);
    if !fs::symlink_metadata(&path).map_err(failure)?.is_file()
        || !fs::canonicalize(&path).map_err(failure)?.starts_with(root)
    {
        return Err("menu resource is outside the installation or is not a file".into());
    }
    let mut file =
        crate::engine::paths::open_regular(&path, crate::engine::paths::FileLinks::Reject)
            .map_err(failure)?;
    if fs::canonicalize(&path).map_err(failure)? != path {
        return Err("menu resource changed while opening".into());
    }
    let info = file.metadata().map_err(failure)?;
    let length = usize::try_from(info.len()).map_err(|error| error.to_string())?;
    if !info.is_file() || !(12..=limit).contains(&length) {
        return Err(format!("invalid file type or size for {name}"));
    }
    let mut bytes = vec![0; length];
    for block in bytes.chunks_mut(64 * 1024) {
        check_cancelled(cancelled)?;
        file.read_exact(block).map_err(failure)?;
    }
    if file.read(&mut [0]).map_err(failure)? != 0 {
        return Err(format!("{name} grew while loading"));
    }
    check_cancelled(cancelled)?;
    inspect(&bytes, kind)?;
    Ok(bytes)
}

fn chunk<'a>(bytes: &mut &'a [u8]) -> Result<(&'a [u8; 4], &'a [u8]), String> {
    let (tag, rest) = bytes.split_first_chunk::<4>().ok_or("missing WebP chunk")?;
    let (size, data) = rest.split_first_chunk::<4>().ok_or("missing WebP length")?;
    let length = usize::try_from(u32::from_le_bytes(*size)).map_err(|error| error.to_string())?;
    let (payload, tail) = data
        .split_at_checked(length)
        .ok_or("truncated WebP chunk")?;
    *bytes = tail.get(length & 1..).ok_or("missing WebP padding")?;
    Ok((tag, payload))
}

fn inspect(bytes: &[u8], kind: Medium) -> Result<(), String> {
    let mut file = bytes;
    let (magic, content) = chunk(&mut file)?;
    if magic != b"RIFF" || !file.is_empty() {
        return Err("invalid WebP container".into());
    }
    let mut chunks = content
        .strip_prefix(b"WEBP")
        .ok_or("missing WebP signature")?;
    let (_, _, max_width, max_height) = kind.limits();
    let mut count = 0_u32;
    while !chunks.is_empty() {
        count = count.saturating_add(1);
        if count > 384 {
            return Err("too many WebP chunks".into());
        }
        let (tag, payload) = chunk(&mut chunks)?;
        match tag {
            b"ANMF" => {
                if !matches!(kind, Medium::Movie) {
                    return Err("poster must be static".into());
                }
                let (header, mut data) = payload.split_at_checked(16).ok_or("short movie frame")?;
                let width = read_u24(header, 6)?.saturating_add(1);
                let height = read_u24(header, 9)?.saturating_add(1);
                if width > max_width
                    || height > max_height
                    || !(16..=250).contains(&read_u24(header, 12)?)
                {
                    return Err("invalid WebP frame dimensions or duration".into());
                }
                let mut image = chunk(&mut data)?;
                if image.0 == b"ALPH" {
                    image = chunk(&mut data)?;
                }
                if !data.is_empty() || dimensions(*image.0, image.1)? != (width, height) {
                    return Err("inconsistent WebP frame dimensions".into());
                }
            }
            b"VP8 " | b"VP8L" => {
                let (width, height) = dimensions(*tag, payload)?;
                if width > max_width || height > max_height || matches!(kind, Medium::Movie) {
                    return Err("misplaced or oversized menu image".into());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn read_u24(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let ([low, middle, high], _) = bytes
        .get(offset..)
        .and_then(<[u8]>::split_first_chunk::<3>)
        .ok_or("truncated movie frame header")?;
    Ok(u32::from_le_bytes([*low, *middle, *high, 0]))
}

fn dimensions(tag: [u8; 4], payload: &[u8]) -> Result<(u32, u32), String> {
    if tag == *b"VP8 " {
        let ([x0, x1, y0, y1], _) = payload
            .get(6..)
            .and_then(<[u8]>::split_first_chunk::<4>)
            .ok_or("truncated VP8 frame header")?;
        return Ok((
            u32::from(u16::from_le_bytes([*x0, *x1]) & 0x3fff),
            u32::from(u16::from_le_bytes([*y0, *y1]) & 0x3fff),
        ));
    }
    if tag == *b"VP8L" {
        let (packed, _) = payload
            .strip_prefix(&[0x2f])
            .and_then(<[u8]>::split_first_chunk::<4>)
            .ok_or("truncated VP8L frame header")?;
        let bits = u32::from_le_bytes(*packed);
        return Ok((
            (bits & 0x3fff).saturating_add(1),
            ((bits >> 14) & 0x3fff).saturating_add(1),
        ));
    }
    Err("unknown movie frame encoding".into())
}
