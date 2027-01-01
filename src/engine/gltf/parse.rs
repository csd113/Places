//! GLB container parsing, document admission and import entry points.

use super::accessor::{json_usize, read_u32_le};
use super::mesh::decode_model;
use super::{
    EXT_TEXTURE_WEBP, GltfError, KHR_MATERIALS_EMISSIVE_STRENGTH, MAX_ENCODED_GLB_BYTES,
    PendingModel, list_len,
};
use crate::engine::level::{MAX_PROP_ANIMATIONS, MAX_PROP_IMAGES, MAX_PROP_MATERIALS};

pub(super) const GLB_MAGIC: u32 = 0x4654_6C67;
pub(super) const CHUNK_JSON: u32 = 0x4E4F_534A;
pub(super) const CHUNK_BIN: u32 = 0x004E_4942;

pub(super) fn parse_glb_with_limits(
    bytes: &[u8],
    uv_max: f32,
    triangle_limit: usize,
) -> Result<PendingModel<'_>, GltfError> {
    let _work = crate::engine::perf::workload::span("model", bytes.len());
    let (json, binary) = parse_container(bytes)?;
    let materials = validate_document_root(&json)?;
    decode_model(&json, binary, materials, uv_max, triangle_limit)
}

pub(in crate::engine) fn parse_animation_supplement(
    bytes: &[u8],
    expected_nodes: &[super::PropNode],
    include: impl Fn(&str) -> bool,
) -> Result<Vec<super::PropAnimation>, GltfError> {
    let _work = crate::engine::perf::workload::span("motion", bytes.len());
    let (json, binary) = parse_container(bytes)?;
    let _materials = validate_document_root(&json)?;
    if super::mesh::animation_nodes(&json)? != expected_nodes {
        return Err(GltfError::new(
            "animation supplement targets a different node hierarchy",
        ));
    }
    super::animation::parse_selected_animations(&json, binary, include)
}

/// Rejects document-level features the prop renderer cannot draw.
///
/// Returns the number of declared materials on success.
fn validate_document_root(json: &serde_json::Value) -> Result<usize, GltfError> {
    validate_extensions(json)?;
    validate_asset_version(json)?;

    let materials = list_len(json, "materials");
    if materials > MAX_PROP_MATERIALS {
        return Err(GltfError::new(format!(
            "prop model declares {materials} materials; the engine ceiling is {MAX_PROP_MATERIALS}"
        )));
    }
    let images = list_len(json, "images");
    if images > MAX_PROP_IMAGES {
        return Err(GltfError::new(format!(
            "prop model embeds {images} images; the engine ceiling is {MAX_PROP_IMAGES}"
        )));
    }
    let animations = list_len(json, "animations");
    if animations > MAX_PROP_ANIMATIONS {
        return Err(GltfError::new(format!(
            "prop model declares {animations} animations; the engine ceiling is {MAX_PROP_ANIMATIONS}"
        )));
    }
    Ok(materials)
}

fn validate_extensions(json: &serde_json::Value) -> Result<(), GltfError> {
    let mut used = false;
    let mut required = false;
    for (key, present) in [
        ("extensionsUsed", &mut used),
        ("extensionsRequired", &mut required),
    ] {
        if let Some(value) = json.get(key) {
            let list = value
                .as_array()
                .ok_or_else(|| GltfError::new(format!("{key} must be an array")))?;
            for entry in list {
                match entry.as_str() {
                    Some(KHR_MATERIALS_EMISSIVE_STRENGTH) => {}
                    Some(EXT_TEXTURE_WEBP) if !*present => *present = true,
                    _ => {
                        return Err(GltfError::new(format!(
                            "invalid or unsupported glTF extension {entry} in {key}"
                        )));
                    }
                }
            }
        }
    }
    if required && !used {
        return Err(GltfError::new(
            "required EXT_texture_webp missing from extensionsUsed",
        ));
    }
    if let Some(textures) = json.get("textures").and_then(serde_json::Value::as_array) {
        for texture in textures {
            if let Some(extension) = texture
                .get("extensions")
                .and_then(|value| value.get(EXT_TEXTURE_WEBP))
            {
                if !used || (!required && texture.get("source").is_none()) {
                    return Err(GltfError::new(
                        "EXT_texture_webp must be declared used and required unless a fallback is supplied",
                    ));
                }
                check_source(json, extension, &["image/webp"])?;
                if texture.get("source").is_some() {
                    check_source(json, texture, &["image/png", "image/jpeg"])?;
                }
            } else {
                check_source(json, texture, &["image/png"])?;
            }
        }
    }
    reject_unknown_extensions(json, false)
}

fn check_source(
    json: &serde_json::Value,
    texture: &serde_json::Value,
    allowed: &[&str],
) -> Result<(), GltfError> {
    let image = texture
        .get("source")
        .and_then(json_usize)
        .and_then(|source| json.get("images")?.as_array()?.get(source))
        .ok_or_else(|| {
            GltfError::new(format!(
                "missing or invalid {} texture source",
                allowed.join(" or ")
            ))
        })?;
    if !image
        .get("mimeType")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|mime| allowed.contains(&mime))
    {
        return Err(GltfError::new(format!(
            "expected {} texture source",
            allowed.join(" or ")
        )));
    }
    Ok(())
}

fn reject_unknown_extensions(value: &serde_json::Value, texture: bool) -> Result<(), GltfError> {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                // `extras` is arbitrary application data, not glTF structure.
                if key == "extras" {
                    continue;
                }
                if key == "extensions" {
                    let extensions = child
                        .as_object()
                        .ok_or_else(|| GltfError::new("invalid glTF extensions object"))?;
                    for name in extensions.keys() {
                        if name != KHR_MATERIALS_EMISSIVE_STRENGTH
                            && !(texture && name == EXT_TEXTURE_WEBP)
                        {
                            return Err(GltfError::new(format!(
                                "unsupported glTF extension {name}"
                            )));
                        }
                    }
                    continue;
                }
                reject_unknown_extensions(child, key == "textures")?;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                reject_unknown_extensions(item, texture)?;
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
    Ok(())
}

/// Requires the glTF 2.0 asset declaration.
fn validate_asset_version(json: &serde_json::Value) -> Result<(), GltfError> {
    match json
        .get("asset")
        .and_then(|asset| asset.get("version"))
        .and_then(|value| value.as_str())
    {
        Some("2.0") => Ok(()),
        Some(other) => Err(GltfError::new(format!(
            "asset.version '{other}' is not glTF 2.0"
        ))),
        None => Err(GltfError::new(
            "asset.version is missing; the file is not a glTF 2.0 asset",
        )),
    }
}

pub(super) fn parse_container(bytes: &[u8]) -> Result<(serde_json::Value, &[u8]), GltfError> {
    if bytes.len() > MAX_ENCODED_GLB_BYTES {
        return Err(GltfError::new("encoded GLB exceeds the 64 MiB size limit"));
    }
    if bytes.len() < 12 {
        return Err(GltfError::new("file is too small to be a GLB"));
    }
    let magic = read_u32_le(bytes, 0)?;
    let version = read_u32_le(bytes, 4)?;
    let declared_length = usize::try_from(read_u32_le(bytes, 8)?).map_err(|error| {
        GltfError::new(format!(
            "GLB declared length does not fit this target: {error}"
        ))
    })?;
    if magic != GLB_MAGIC {
        return Err(GltfError::new(
            "not a GLB file; prop models must be self-contained .glb assets",
        ));
    }
    if version != 2 {
        return Err(GltfError::new(format!(
            "unsupported glTF container version {version}; only glTF 2.0 is supported"
        )));
    }
    if declared_length != bytes.len() {
        return Err(GltfError::new(
            "GLB header length does not match the file size",
        ));
    }

    let mut offset: usize = 12;
    let mut json: Option<serde_json::Value> = None;
    let mut binary = None;
    while offset < declared_length {
        if offset
            .checked_add(8)
            .is_none_or(|header_end| header_end > declared_length)
        {
            return Err(GltfError::new("GLB chunk header is truncated"));
        }
        let length = usize::try_from(read_u32_le(bytes, offset)?).map_err(|error| {
            GltfError::new(format!(
                "GLB chunk length does not fit this target: {error}"
            ))
        })?;
        let kind_offset = offset
            .checked_add(4)
            .ok_or_else(|| GltfError::new("GLB chunk offset overflows"))?;
        let kind = read_u32_le(bytes, kind_offset)?;
        if offset == 12 && kind != CHUNK_JSON {
            return Err(GltfError::new("the first GLB chunk must be JSON"));
        }
        if !length.is_multiple_of(4) {
            return Err(GltfError::new(
                "GLB chunk length is not aligned to four bytes",
            ));
        }
        let start = offset
            .checked_add(8)
            .ok_or_else(|| GltfError::new("GLB chunk offset overflows"))?;
        let Some(end) = start.checked_add(length) else {
            return Err(GltfError::new("GLB chunk length overflows"));
        };
        if end > declared_length || end > bytes.len() {
            return Err(GltfError::new("GLB chunk is truncated"));
        }
        match kind {
            CHUNK_JSON => {
                if json.is_some() {
                    return Err(GltfError::new("GLB has more than one JSON chunk"));
                }
                let text = std::str::from_utf8(
                    bytes
                        .get(start..end)
                        .ok_or_else(|| GltfError::new("GLB chunk is truncated"))?,
                )
                .map_err(|error| {
                    GltfError::new(format!("GLB JSON chunk is not valid UTF-8: {error}"))
                })?;
                let value: serde_json::Value =
                    serde_json::from_str(text.trim_end_matches(['\0', ' ']))
                        .map_err(|error| GltfError::new(format!("Invalid glTF JSON: {error}")))?;
                json = Some(value);
            }
            CHUNK_BIN => {
                if binary.is_some() {
                    return Err(GltfError::new("GLB has more than one binary chunk"));
                }
                binary = Some(
                    bytes
                        .get(start..end)
                        .ok_or_else(|| GltfError::new("GLB chunk is truncated"))?,
                );
            }
            _ => {}
        }
        offset = end;
    }

    let json_chunk = json.ok_or_else(|| GltfError::new("GLB has no JSON chunk"))?;
    let payload = validate_binary_buffer(&json_chunk, binary.unwrap_or_default())?;
    Ok((json_chunk, payload))
}

/// Only the GLB's one local buffer is available to every view. Restrict reads
/// to its declared length, excluding the container's optional alignment bytes.
fn validate_binary_buffer<'a>(
    json: &serde_json::Value,
    binary: &'a [u8],
) -> Result<&'a [u8], GltfError> {
    let buffers = json
        .get("buffers")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| GltfError::new("self-contained GLB has no buffers array"))?;
    let [buffer] = buffers.as_slice() else {
        return Err(GltfError::new(
            "self-contained GLB must declare exactly one buffer",
        ));
    };
    if buffer.get("uri").is_some() {
        return Err(GltfError::new(
            "external or data-URI buffers are not supported",
        ));
    }
    let length = buffer
        .get("byteLength")
        .and_then(json_usize)
        .filter(|length| *length > 0)
        .ok_or_else(|| GltfError::new("GLB buffer has no positive byteLength"))?;
    if binary
        .len()
        .checked_sub(length)
        .is_none_or(|padding| padding > 3)
    {
        return Err(GltfError::new(
            "GLB binary chunk does not match buffer byteLength",
        ));
    }
    if let Some(views) = json
        .get("bufferViews")
        .and_then(serde_json::Value::as_array)
    {
        for view in views {
            if view.get("buffer").and_then(json_usize) != Some(0) {
                return Err(GltfError::new(
                    "bufferView must reference the GLB's local buffer 0",
                ));
            }
        }
    }
    binary
        .get(..length)
        .ok_or_else(|| GltfError::new("GLB buffer is truncated"))
}
