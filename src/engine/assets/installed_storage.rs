//! Byte-exact storage for packaged textures and GLBs. Consumers still see ordinary
//! files at their logical identities, including their original SHA-256.
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use crate::engine::package::{binary::Reader, hash, normalize_entry_name};

pub const MAGIC: &[u8; 8] = b"PLASSET1";
const MAX_PARTS: u16 = 32;
const MAX_RELATIVE_BYTES: u16 = 512;
const STORE: &str = "shared/packed";

pub(super) fn expand(
    path: &Path,
    expected_root: Option<&Path>,
    bytes: &[u8],
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut reader = Reader::new(
        bytes
            .strip_prefix(MAGIC)
            .ok_or("Missing packed asset signature")?,
    );
    let name_bytes = reader.u16()?;
    let parts = reader.u16()?;
    let size = usize::try_from(reader.u32()?).map_err(|error| error.to_string())?;
    if !(1..=MAX_RELATIVE_BYTES).contains(&name_bytes) {
        return Err("Packed asset path length is out of bounds".into());
    }
    if !(1..=MAX_PARTS).contains(&parts) || size > max_bytes {
        return Err("Packed asset exceeds its bounds".into());
    }
    let digest = reader.bytes(64)?;
    let name = std::str::from_utf8(reader.bytes(usize::from(name_bytes))?)
        .map_err(|error| error.to_string())?;
    let name_path = Path::new(name);
    if normalize_entry_name(name).as_deref() != Some(name)
        || !matches!(
            name_path.extension().and_then(|ext| ext.to_str()),
            Some("png" | "webp" | "glb")
        )
    {
        return Err("Invalid packed asset logical path".into());
    }
    let root = expected_root
        .or_else(|| {
            path.ancestors()
                .skip(1)
                .find(|parent| parent.join(super::CATALOG_FILE_NAME).is_file())
        })
        .ok_or("Packed asset has no asset root")?;
    if root.join(name_path) != path {
        return Err("Packed asset reference was moved or points outside its asset root".into());
    }
    let canonical_root = fs::canonicalize(root).map_err(|error| error.to_string())?;
    let mut output = Vec::with_capacity(size);
    for _ in 0..parts {
        crate::engine::resources::checkpoint()?;
        let kind = reader.u8()?;
        let length = usize::try_from(reader.u32()?).map_err(|error| error.to_string())?;
        if length > size.saturating_sub(output.len()) {
            return Err("Packed asset part exceeds its declared size".into());
        }
        match kind {
            0 => output.extend_from_slice(reader.bytes(length)?),
            1 | 2 => append_reference(&canonical_root, &mut reader, &mut output, length, kind)?,
            _ => return Err("Unknown packed asset part type".into()),
        }
    }
    if !reader.is_empty() || output.len() != size || hash::sha256_hex(&output).as_bytes() != digest
    {
        return Err("Packed asset length or SHA-256 differs from its declared identity".into());
    }
    Ok(output)
}

fn append_reference(
    root: &Path,
    reader: &mut Reader<'_>,
    output: &mut Vec<u8>,
    length: usize,
    kind: u8,
) -> Result<(), String> {
    let start = u64::from(reader.u32()?);
    let key = std::str::from_utf8(reader.bytes(64)?).map_err(|error| error.to_string())?;
    if !key
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("Invalid packed asset blob identity".into());
    }
    let suffix = if kind == 1 { "bin" } else { "glb" };
    let store = root.join(STORE);
    let path = fs::canonicalize(store.join(format!("{key}.{suffix}")))
        .map_err(|error| error.to_string())?;
    if path.parent() != Some(store.as_path()) {
        return Err("Packed asset blob escapes its store".into());
    }
    let mut file = crate::engine::package::archive::open_file(&path)?;
    let end = start
        .checked_add(u64::try_from(length).map_err(|error| error.to_string())?)
        .ok_or("Packed asset blob offset overflow")?;
    if end > file.metadata().map_err(|error| error.to_string())?.len() {
        return Err("Packed asset blob range is truncated".into());
    }
    let _position = file
        .seek(SeekFrom::Start(start))
        .map_err(|error| error.to_string())?;
    let start_output = output.len();
    let end_output = start_output
        .checked_add(length)
        .ok_or("Packed asset output range overflow")?;
    output.resize(end_output, 0);
    let target = output
        .get_mut(start_output..)
        .ok_or("Packed asset output range is out of bounds")?;
    file.read_exact(target).map_err(|error| error.to_string())
}
