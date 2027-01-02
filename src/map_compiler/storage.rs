//! Exact prepared-prop factoring and compressed archive size selection.
//! Kept separate from geometry preparation, validation and publication.

use super::build::{BlobMap, insert_blob};
use crate::engine::package::hash::blob_name;
use crate::engine::package::manifest::WorldEntries;

pub(super) fn declare_prop_storage(
    required: &mut Vec<String>,
    recipe: Option<&[u8]>,
) -> Result<(), String> {
    required.retain(|capability| !capability.starts_with("props-shared-streams"));
    if let Some(bytes) = recipe {
        let version = crate::engine::package::shared_props::read_recipe(bytes)?.version();
        required.push("props-shared-streams".into());
        required.push(format!("props-shared-streams-v{version}"));
    }
    Ok(())
}

/// Preserve the exact prepared record stream while sharing repeated model
/// data between placements.
pub(super) fn factor_prepared_props(
    world: &mut WorldEntries,
    blobs: &mut BlobMap,
    destination: &std::path::Path,
    compact: bool,
) -> Result<(), String> {
    // Bound layout searches and reserve level 19 for compact publication.
    let compression = if compact { 9 } else { 6 };
    let original = &blobs
        .get(&world.props)
        .ok_or("prepared prop record is missing")?
        .bytes;
    let original_bytes = original.len();
    let (mut factored, shared_archive_bytes) =
        best_factoring(&[original.as_slice()], compression, destination)?;
    let mut recipes_fit = true;
    for recipe in &factored.recipes {
        if !crate::engine::package::shared_props::recipe_fits_runtime_budget(recipe)? {
            recipes_fit = false;
        }
    }
    if !recipes_fit {
        return factored.cleanup();
    }
    let stored_bytes = factored
        .recipes
        .iter()
        .fold(0_usize, |total, bytes| total.saturating_add(bytes.len()))
        .saturating_add(factored.segment_bytes());
    // A tiny or nonrepeated model set need not pay for a dictionary.
    if stored_bytes >= original_bytes {
        return factored.cleanup();
    }
    super::progress::stage("sizing original prepared props");
    let original_archive_bytes =
        compressed_entries_bytes([(world.props.as_str(), original.as_slice())], compression)?;
    if shared_archive_bytes >= original_archive_bytes {
        return factored.cleanup();
    }
    // Selection no longer needs the complete originals. Retire them before
    // loading the winning segments, one bounded verified segment at a time.
    super::progress::stage("installing selected prepared props");
    let [recipe] = <[_; 1]>::try_from(std::mem::take(&mut factored.recipes))
        .map_err(|recipes| format!("expected one prepared prop recipe, got {}", recipes.len()))?;
    drop(blobs.remove(&world.props));
    for segment in factored.segments() {
        super::progress::check_cancelled()?;
        let bytes = segment.read_verified()?;
        let _name = insert_blob(blobs, bytes, ".props.shared", "props-shared")?;
    }
    world.props = insert_blob(blobs, recipe, ".props.recipe", "props")?;
    factored.cleanup()?;
    crate::engine::logging::info(format_args!(
        "[compiler] prepared props exact sharing: {original_bytes} -> {stored_bytes} raw bytes; {original_archive_bytes} -> {shared_archive_bytes} archive bytes including manifest allowance"
    ));
    Ok(())
}

/// Count both storage alternatives with the publication codec before choosing.
/// ZIP names, headers and directory entries are measured by the same writer;
/// a deliberately generous manifest allowance includes each replacement/new
/// entry plus world references, the capability and JSON framing changes.
fn best_factoring(
    records: &[&[u8]],
    compression: i64,
    destination: &std::path::Path,
) -> Result<(crate::engine::package::shared_props::StagedProps, u64), String> {
    use crate::engine::package::shared_props::SHARED_PROPS_RECIPE_VERSION;
    let check = &super::progress::check_cancelled;
    let established = stage_candidate(records, 2, destination, check)?;
    let established_size = prepared_props_archive_size(&established, compression)?;
    let established_bytes = u64::try_from(established.segment_bytes()).unwrap_or(u64::MAX);
    // Keep the first candidate only when the staging filesystem can hold both
    // candidates plus a fixed safety margin. Otherwise preserve the original
    // cleanup-and-restage behavior instead of risking a full disk.
    let required = established_bytes
        .saturating_mul(3)
        .saturating_add(STAGING_HEADROOM_BYTES);
    let keep_established = free_staging_bytes(destination).is_some_and(|free| free >= required);
    let retained_established = if keep_established {
        Some(established)
    } else {
        established.cleanup()?;
        None
    };
    let shuffled = stage_candidate(records, SHARED_PROPS_RECIPE_VERSION, destination, check)?;
    let shuffled_size = prepared_props_archive_size(&shuffled, compression)?;
    if shuffled_size < established_size {
        if let Some(retained) = retained_established {
            retained.cleanup()?;
        }
        Ok((shuffled, shuffled_size))
    } else {
        shuffled.cleanup()?;
        match retained_established {
            Some(retained) => Ok((retained, established_size)),
            None => Ok((
                stage_candidate(records, 2, destination, check)?,
                established_size,
            )),
        }
    }
}

const STAGING_HEADROOM_BYTES: u64 = 512 * 1024 * 1024;

#[cfg(unix)]
fn free_staging_bytes(destination: &std::path::Path) -> Option<u64> {
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let stat = rustix::fs::statvfs(parent).ok()?;
    let block = if stat.f_frsize == 0 {
        stat.f_bsize
    } else {
        stat.f_frsize
    };
    Some(stat.f_bavail.saturating_mul(block))
}

#[cfg(not(unix))]
const fn free_staging_bytes(_destination: &std::path::Path) -> Option<u64> {
    None
}

fn stage_candidate(
    records: &[&[u8]],
    version: u16,
    destination: &std::path::Path,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<crate::engine::package::shared_props::StagedProps, String> {
    super::progress::stage(format!("staging prepared props v{version}"));
    let staged = crate::engine::package::shared_props::factor_props_staged(
        records,
        version,
        destination,
        check,
    )?;
    super::progress::stage(format!("sizing staged prepared props v{version}"));
    Ok(staged)
}

fn prepared_props_archive_size(
    factored: &crate::engine::package::shared_props::StagedProps,
    compression: i64,
) -> Result<u64, String> {
    for recipe in &factored.recipes {
        if !crate::engine::package::shared_props::recipe_fits_runtime_budget(recipe)? {
            return Ok(u64::MAX);
        }
    }
    let shared_names: Vec<String> = factored
        .recipes
        .iter()
        .map(|bytes| blob_name(bytes, ".props.recipe"))
        .chain(
            factored
                .segments()
                .iter()
                .map(crate::engine::package::shared_props::StagedSegment::name),
        )
        .collect();
    let shared = compressed_staged_bytes(factored, &shared_names, compression)?;
    let changed_entries = u64::try_from(shared_names.len())
        .map_err(|error| format!("shared prop manifest entry count is too large: {error}"))?;
    let manifest_allowance = changed_entries
        .checked_mul(1024)
        .and_then(|bytes| bytes.checked_add(1024))
        .ok_or_else(|| "shared prop manifest allowance overflows".to_string())?;
    let proposed = shared
        .checked_add(manifest_allowance)
        .ok_or_else(|| "shared prop archive size estimate overflows".to_string())?;
    Ok(proposed)
}

fn compressed_entries_bytes<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    compression: i64,
) -> Result<u64, String> {
    use std::io::Write as _;

    let mut writer = zip::ZipWriter::new(ArchiveSizeCounter::default());
    for (name, bytes) in entries {
        let options = crate::engine::package::archive::file_options(name, compression);
        writer
            .start_file(name, options)
            .map_err(|error| format!("could not estimate prop entry '{name}': {error}"))?;
        for chunk in bytes.chunks(crate::engine::package::shared_props::SHARED_PROPS_CHUNK_BYTES) {
            super::progress::check_cancelled()?;
            writer.write_all(chunk).map_err(|error| {
                format!("could not compress prop entry '{name}' for sizing: {error}")
            })?;
        }
    }
    writer
        .finish()
        .map(|counter| counter.length)
        .map_err(|error| format!("could not finish prop archive size estimate: {error}"))
}

fn compressed_staged_bytes(
    factored: &crate::engine::package::shared_props::StagedProps,
    names: &[String],
    compression: i64,
) -> Result<u64, String> {
    use sha2::{Digest as _, Sha256};
    use std::io::{Read as _, Write as _};
    let mut writer = zip::ZipWriter::new(ArchiveSizeCounter::default());
    let mut names_iter = names.iter();
    for bytes in &factored.recipes {
        let name = names_iter.next().ok_or("Missing prop recipe name")?;
        writer
            .start_file(
                name,
                crate::engine::package::archive::file_options(name, compression),
            )
            .map_err(|e| e.to_string())?;
        for chunk in bytes.chunks(crate::engine::package::shared_props::SHARED_PROPS_CHUNK_BYTES) {
            super::progress::check_cancelled()?;
            writer.write_all(chunk).map_err(|e| e.to_string())?;
        }
    }
    let mut buffer = vec![0; crate::engine::package::shared_props::SHARED_PROPS_CHUNK_BYTES];
    for segment in factored.segments() {
        let name = names_iter.next().ok_or("Missing prop segment name")?;
        writer
            .start_file(
                name,
                crate::engine::package::archive::file_options(name, compression),
            )
            .map_err(|e| e.to_string())?;
        let mut file = std::fs::File::open(&segment.path).map_err(|e| e.to_string())?;
        let mut hash = Sha256::new();
        let mut total = 0_u64;
        loop {
            super::progress::check_cancelled()?;
            let count = file.read(&mut buffer).map_err(|e| e.to_string())?;
            if count == 0 {
                break;
            }
            total = total
                .checked_add(u64::try_from(count).map_err(|e| e.to_string())?)
                .filter(|prospective| {
                    *prospective
                        <= crate::engine::package::shared_props::MAX_SHARED_PROPS_SEGMENT_BYTES
                })
                .ok_or("Staged prop segment exceeds size limit")?;
            let bytes = buffer.get(..count).ok_or("Prop sizing buffer overflow")?;
            hash.update(bytes);
            writer.write_all(bytes).map_err(|e| e.to_string())?;
        }
        let identity = crate::engine::package::hash::digest_hex(&hash.finalize());
        if segment.name() != format!("blobs/{identity}.props.shared") {
            return Err("Staged prop segment changed during sizing".into());
        }
    }
    writer
        .finish()
        .map(|counter| counter.length)
        .map_err(|e| e.to_string())
}

/// A ZIP-compatible seekable sink that retains no compressed payload bytes.
#[derive(Default)]
struct ArchiveSizeCounter {
    position: u64,
    length: u64,
}

impl std::io::Write for ArchiveSizeCounter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let count = u64::try_from(bytes.len()).map_err(std::io::Error::other)?;
        self.position = self
            .position
            .checked_add(count)
            .ok_or_else(|| std::io::Error::other("prop archive size counter overflows"))?;
        self.length = self.length.max(self.position);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl std::io::Seek for ArchiveSizeCounter {
    fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
        let next = match position {
            std::io::SeekFrom::Start(offset) => Some(offset),
            std::io::SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            std::io::SeekFrom::End(offset) => self.length.checked_add_signed(offset),
        };
        self.position = next.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "prop archive size counter seek is out of bounds",
            )
        })?;
        Ok(self.position)
    }
}
