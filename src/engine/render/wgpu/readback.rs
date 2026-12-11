//! Texture staging and row compaction shared by frame and HDR probe captures.
//! Readback is explicit developer/compiler work, outside ordinary frame draws.

use super::reflections::probe_mip_edge;

pub(super) fn poll_offline_capture(
    device: &wgpu::Device,
    poll: wgpu::wgt::PollType<wgpu::wgc::SubmissionIndex>,
) -> Result<(), String> {
    // The native core poll fires callbacks and returns device errors that
    // wgpu 31's public Device::poll turns into panics.
    let core = device
        .as_core()
        .ok_or("offline capture requires a native wgpu device")?;
    let _status = core.poll(poll).map_err(|error| error.to_string())?;
    core.check_is_valid().map_err(|error| error.to_string())
}

#[derive(Clone, Copy)]
enum ReadbackKind {
    Capture,
    Probe,
}

impl ReadbackKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Probe => "probe",
        }
    }

    const fn bytes_per_texel(self) -> u32 {
        match self {
            Self::Capture => 4,
            Self::Probe => 8,
        }
    }

    const fn buffer_label(self) -> &'static str {
        match self {
            Self::Capture => "places-wgpu-capture-readback",
            Self::Probe => "places-wgpu-probe-readback",
        }
    }

    const fn copy_label(self) -> &'static str {
        match self {
            Self::Capture => "places-wgpu-capture-copy",
            Self::Probe => "places-wgpu-probe-copy",
        }
    }
}

/// Reads all six cube faces of one mip level as tightly packed RGBA16F bytes.
///
/// One staging buffer and one submission carry every face, so the CPU path
/// maps once per probe instead of once per face. Face order and row
/// compaction match the historical per-face read.
pub(super) fn read_back_cube_faces(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    face_size: u32,
    level: u32,
) -> Result<[Vec<u8>; 6], String> {
    let edge = probe_mip_edge(face_size, level)
        .ok_or_else(|| format!("probe has no mip level {level}"))?;
    let kind = ReadbackKind::Probe;
    let name = kind.name();
    let unpadded_bytes_per_row = edge.saturating_mul(kind.bytes_per_texel());
    let padded_bytes_per_row = unpadded_bytes_per_row
        .div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        .saturating_mul(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let face_bytes = u64::from(padded_bytes_per_row).saturating_mul(u64::from(edge));
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(kind.buffer_label()),
        size: face_bytes.saturating_mul(6),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some(kind.copy_label()),
    });
    for face in 0..6_u32 {
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: level,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: 0,
                    z: face,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: face_bytes.saturating_mul(u64::from(face)),
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(edge),
                },
            },
            wgpu::Extent3d {
                width: edge,
                height: edge,
                depth_or_array_layers: 1,
            },
        );
    }
    let _submission = queue
        .submit([encoder.finish()])
        .ok_or("GPU cube face readback submission failed")?;
    let slice = buffer.slice(..);
    let (sender, receiver) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        // A closed receiver means the caller gave up.
        let _delivery_to_optional_receiver = sender.send(result);
    });
    poll_offline_capture(device, wgpu::wgt::PollType::wait_indefinitely())
        .map_err(|error| format!("wgpu could not wait for the {name} read-back: {error}"))?;
    receiver
        .try_recv()
        .map_err(|error| format!("the wgpu {name} read-back callback was lost: {error}"))?
        .map_err(|error| format!("wgpu could not map the {name} buffer: {error}"))?;
    let height = usize::try_from(edge).unwrap_or(usize::MAX);
    let row = usize::try_from(unpadded_bytes_per_row).unwrap_or(usize::MAX);
    let padded = usize::try_from(padded_bytes_per_row).unwrap_or(usize::MAX);
    let mut faces = Vec::with_capacity(6);
    {
        let mapped = slice
            .get_mapped_range()
            .map_err(|error| format!("wgpu could not read the mapped {name} buffer: {error}"))?;
        for face in 0..6_u32 {
            let offset = usize::try_from(face_bytes.saturating_mul(u64::from(face)))
                .map_err(|error| format!("{name} face offset is too large: {error}"))?;
            faces.push(compact_rows(&mapped, offset, row, height, padded, name)?);
        }
    }
    buffer.unmap();
    faces.try_into().map_err(|decoded_faces: Vec<Vec<u8>>| {
        format!("{name} read-back produced {} faces", decoded_faces.len())
    })
}

/// Reads the presented target as a top-down RGBA8 image, restoring RGBA order
/// when the configured surface format stores BGRA bytes.
pub(super) fn read_back_rgba(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> Result<crate::engine::loader::RawImage, String> {
    let mut rgba = read_texture(
        device,
        queue,
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        width,
        height,
        ReadbackKind::Capture,
    )?;
    if matches!(
        format,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
    ) {
        for texel in rgba.as_chunks_mut::<4>().0 {
            texel.swap(0, 2);
        }
    }
    Ok(crate::engine::loader::RawImage::new(width, height, rgba))
}

/// The source must already have been rendered and submitted. This submits
/// only the copy, maps its aligned staging buffer, and removes row padding.
fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    source: wgpu::TexelCopyTextureInfo<'_>,
    width: u32,
    height: u32,
    kind: ReadbackKind,
) -> Result<Vec<u8>, String> {
    let name = kind.name();
    let unpadded_bytes_per_row = width.saturating_mul(kind.bytes_per_texel());
    let padded_bytes_per_row = unpadded_bytes_per_row
        .div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        .saturating_mul(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(kind.buffer_label()),
        size: u64::from(padded_bytes_per_row).saturating_mul(u64::from(height)),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some(kind.copy_label()),
    });
    encoder.copy_texture_to_buffer(
        source,
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let _submission = queue
        .submit([encoder.finish()])
        .ok_or("GPU texture readback submission failed")?;
    let slice = buffer.slice(..);
    let (sender, receiver) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        // A closed receiver means the caller gave up.
        let _delivery_to_optional_receiver = sender.send(result);
    });
    let _poll_status = device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|error| format!("wgpu could not wait for the {name} read-back: {error}"))?;
    receiver
        .recv()
        .map_err(|error| format!("the wgpu {name} read-back callback was lost: {error}"))?
        .map_err(|error| format!("wgpu could not map the {name} buffer: {error}"))?;

    let height_usize = usize::try_from(height).unwrap_or(usize::MAX);
    let row_usize = usize::try_from(unpadded_bytes_per_row).unwrap_or(usize::MAX);
    let padded_usize = usize::try_from(padded_bytes_per_row).unwrap_or(usize::MAX);
    let pixels = {
        let mapped = slice
            .get_mapped_range()
            .map_err(|error| format!("wgpu could not read the mapped {name} buffer: {error}"))?;
        compact_rows(&mapped, 0, row_usize, height_usize, padded_usize, name)
    }?;
    buffer.unmap();
    Ok(pixels)
}

/// Removes row padding from one region of a mapped staging buffer.
fn compact_rows(
    mapped: &[u8],
    offset: usize,
    row: usize,
    height: usize,
    padded: usize,
    name: &str,
) -> Result<Vec<u8>, String> {
    let mut pixels = vec![0_u8; row.saturating_mul(height)];
    for row_index in 0..height {
        let source_offset = offset
            .checked_add(row_index.saturating_mul(padded))
            .ok_or_else(|| format!("{name} staging offset overflows"))?;
        let target_offset = row_index.saturating_mul(row);
        let from = mapped
            .get(source_offset..source_offset.saturating_add(row))
            .ok_or_else(|| format!("{name} staging row runs past its buffer"))?;
        let to = pixels
            .get_mut(target_offset..target_offset.saturating_add(row))
            .ok_or_else(|| format!("{name} row runs past its image"))?;
        to.copy_from_slice(from);
    }
    Ok(pixels)
}
