//! SHA-256 helpers for package integrity and content-addressed blob names.

use sha2::{Digest, Sha256};

/// Lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest_hex(&digest)
}

/// Preparation and package verification can process very large records.
pub(crate) fn sha256_checked(bytes: &[u8]) -> Result<String, String> {
    let mut digest = Sha256::new();
    for chunk in bytes.chunks(64 * 1024) {
        crate::engine::progress::check_cancelled()?;
        digest.update(chunk);
    }
    Ok(digest_hex(&digest.finalize()))
}

pub(crate) fn authored_slot(id: &str) -> u64 {
    let digest: [u8; 32] = Sha256::digest(id.as_bytes()).into();
    digest
        .first_chunk::<8>()
        .copied()
        .map_or(0, u64::from_be_bytes)
}

/// Lowercase hexadecimal for digest bytes, including leading zeroes.
#[must_use]
pub fn digest_hex(digest: &[u8]) -> String {
    let mut text = String::with_capacity(64);
    for byte in digest {
        text.push(char::from_digit(u32::from(*byte >> 4_i32), 16).unwrap_or('0'));
        text.push(char::from_digit(u32::from(*byte & 0x0f), 16).unwrap_or('0'));
    }
    text
}

/// The content-addressed blob name for `bytes` with the given `suffix`
/// (including its leading dot, e.g. `.mesh`).
#[must_use]
pub fn blob_name(bytes: &[u8], suffix: &str) -> String {
    format!("blobs/{}{suffix}", sha256_hex(bytes))
}

/// The SHA-256 hex prefix embedded in a `blobs/<hex><suffix>` name.
#[must_use]
pub fn sha256_from_blob_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix("blobs/")?;
    let (hex, _suffix) = rest.split_once('.')?;
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex.to_ascii_lowercase())
}

/// SHA-256 of a file's bytes, as lowercase hex, with bounded streaming storage.
///
/// # Errors
/// Returns an error when the file cannot be opened or read.
pub fn sha256_file(path: &std::path::Path) -> Result<String, String> {
    let file = std::fs::File::open(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    sha256_reader(file).map_err(|error| format!("could not read {}: {error}", path.display()))
}

pub(crate) fn sha256_reader(mut file: impl std::io::Read) -> Result<String, String> {
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 8_192];
    loop {
        crate::engine::progress::check_cancelled()?;
        let count = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if count == 0 {
            break;
        }
        hasher.update(buffer.get(..count).ok_or("file read exceeds hash buffer")?);
    }
    Ok(digest_hex(&hasher.finalize()))
}
