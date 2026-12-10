//! Exact prepared-prop factoring and compressed archive size selection.
//! Kept separate from validation, lighting preparation and package publication.

use std::collections::BTreeSet;

use super::{BlobMap, insert_blob};
use crate::engine::package::hash::blob_name;
use crate::engine::package::manifest::Variant;

/// Lossless storage migration. It verifies the complete input, preserves exact
/// semantics/source/provenance, and never prepares geometry or solves light.
/// A new destination is required; cancellation cannot replace the usable input.
pub(super) fn optimize(request: &super::BuildRequest) -> Result<super::BuildReport, String> {
    optimize_with_level(request, 9)
}

/// Explicit slower lossless archive profile; preparation and layout selection
/// stay identical to the balanced migration rather than repeating expensive
/// searches with the high compression level.
pub(super) fn optimize_compact(
    request: &super::BuildRequest,
) -> Result<super::BuildReport, String> {
    optimize_with_level(request, 19)
}

fn optimize_with_level(
    request: &super::BuildRequest,
    compression: i64,
) -> Result<super::BuildReport, String> {
    let scope = super::progress::BuildScope::start(&request.source, Some("storage migration"));
    let result = optimize_inner(request, compression);
    scope.finish(&result);
    result
}

fn optimize_inner(
    request: &super::BuildRequest,
    compression: i64,
) -> Result<super::BuildReport, String> {
    use crate::engine::package::{archive, project};
    let started = std::time::Instant::now();
    let publication = super::publication::Guard::new(&request.source, &request.out)?;
    if request.out.symlink_metadata().is_ok() || request.out == request.source {
        return Err("Storage optimization requires a new output filename".into());
    }
    if request
        .out
        .extension()
        .is_none_or(|extension| extension != "placesmap")
    {
        return Err("Storage output requires a .placesmap filename".into());
    }
    let validated = super::validate(&request.source)?;
    if !validated.dependencies_intact {
        return Err("Storage migration refuses changed or missing installed dependencies".into());
    }
    let temporary = archive::create_temporary_directory(&request.out)?;
    let result = (|| {
        let mut reader = super::open_package(&request.source)?;
        let mut index = project::read_index(&mut reader)?;
        let mut spool = super::project_spool::ProjectSpool::new(&temporary)?;
        if let Some(project) = index.as_mut() {
            project.package_format = project::PROJECT_FORMAT_VERSION;
            for source in project.sources.values_mut() {
                *source =
                    spool.add_entry(&mut reader, source, &super::progress::check_cancelled)?;
            }
        }
        let ids = index.as_ref().map_or_else(
            || vec![None],
            |project| {
                project
                    .levels
                    .iter()
                    .map(|level| Some(level.id.clone()))
                    .collect()
            },
        );
        for id in ids {
            super::progress::check_cancelled()?;
            let (manifest, records) =
                optimize_member(&request.source, id.as_deref(), &mut spool, &request.out)?;
            if let Some(project) = index.as_mut() {
                let member = project
                    .levels
                    .iter_mut()
                    .find(|member| member.id == manifest.id)
                    .ok_or("Project member disappeared")?;
                member.records = records;
            } else {
                publish_ordinary(request, &publication, records, spool, compression)?;
                return storage_report(request, started);
            }
        }
        let project = index.ok_or("Project index disappeared")?;
        let (entries, _) = super::distribution::package_entries(&project, spool, &temporary)?;
        super::progress::stage(if compression == 19 {
            "compressing compact archive"
        } else {
            "compressing archive"
        });
        archive::write_project_archive_files_with_level_guarded(
            &request.out,
            entries,
            super::progress::check_cancelled,
            || publication.check(),
            compression,
        )?;
        storage_report(request, started)
    })();
    let cleanup = std::fs::remove_dir_all(&temporary);
    match (result, cleanup) {
        (Ok(report), Ok(())) => Ok(report),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(format!(
            "Storage output published; staging cleanup failed: {error}"
        )),
    }
}

fn publish_ordinary(
    request: &super::BuildRequest,
    publication: &super::publication::Guard,
    records: std::collections::BTreeMap<String, String>,
    spool: super::project_spool::ProjectSpool,
    compression: i64,
) -> Result<(), String> {
    use crate::engine::package::archive;
    let entries = spool.into_entries();
    let lookup: std::collections::BTreeMap<_, _> = entries
        .into_iter()
        .map(|entry| (entry.name.clone(), entry))
        .collect();
    let ordinary = records
        .into_iter()
        .map(|(name, physical)| {
            let entry = lookup
                .get(&physical)
                .ok_or("Storage spool record disappeared")?;
            Ok(archive::SpoolEntry {
                compressed: None,
                name,
                path: entry.path.clone(),
                bytes: entry.bytes,
                sha256: entry.sha256.clone(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    super::progress::stage(if compression == 19 {
        "compressing compact archive"
    } else {
        "compressing archive"
    });
    archive::write_archive_files_with_level_guarded(
        &request.out,
        ordinary,
        super::progress::check_cancelled,
        || publication.check(),
        compression,
    )?;
    Ok(())
}

fn optimize_member(
    source: &std::path::Path,
    id: Option<&str>,
    spool: &mut super::project_spool::ProjectSpool,
    destination: &std::path::Path,
) -> Result<
    (
        crate::engine::package::Manifest,
        std::collections::BTreeMap<String, String>,
    ),
    String,
> {
    use crate::engine::package::{PackageEntry, PackageReader, project};
    use std::fs::File;
    let mut selected = PackageReader::new(File::open(source).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    project::select(&mut selected, id)?;
    let mut manifest = super::read_manifest(&mut selected)?;
    if !manifest
        .required_capabilities
        .iter()
        .any(|capability| capability == "zip-zstd-v1")
    {
        manifest.required_capabilities.push("zip-zstd-v1".into());
    }
    // Runtime admission is required, but its decoded world is not an input to
    // exact record factoring. Retire it before allocating migration buffers.
    drop(crate::engine::package::world::open_level(
        source,
        &manifest.id,
    )?);
    super::progress::stage(format!("lossless prop storage migration: {}", manifest.id));
    let mut blobs = super::BlobMap::new();
    let names: BTreeSet<String> = manifest
        .variants
        .iter()
        .flat_map(|variant| {
            std::iter::once(variant.entries.props.clone()).chain(
                variant
                    .entries
                    .static_light_off
                    .as_ref()
                    .map(|state| state.props.clone()),
            )
        })
        .collect();
    for name in names {
        let bytes = crate::engine::package::shared_props::read_record(&mut selected, &name)?;
        let replacement = super::insert_blob(&mut blobs, bytes, ".props", "props");
        for variant in &mut manifest.variants {
            if variant.entries.props == name {
                variant.entries.props.clone_from(&replacement);
            }
            if let Some(state) = variant.entries.static_light_off.as_mut()
                && state.props == name
            {
                state.props.clone_from(&replacement);
            }
        }
    }
    let replaced_atlases = factor_lightmap_constants(&mut selected, &mut manifest, &mut blobs)?;
    factor_prepared_props_with_compression(&mut manifest.variants, &mut blobs, 9, destination)?;
    let mut records = std::collections::BTreeMap::new();
    manifest.entries.retain(|entry| {
        !matches!(entry.role.as_str(), "props" | "props-shared")
            && !replaced_atlases.contains(&entry.name)
    });
    for entry in &manifest.entries {
        let physical = spool.add_entry(
            &mut selected,
            &entry.name,
            &super::progress::check_cancelled,
        )?;
        drop(records.insert(entry.name.clone(), physical));
    }
    let mut shared_version = 0;
    for (name, record) in &blobs {
        if name.ends_with(".props.recipe") {
            shared_version = shared_version
                .max(crate::engine::package::shared_props::read_recipe(&record.bytes)?.version());
        }
    }
    manifest
        .required_capabilities
        .retain(|capability| !capability.starts_with("props-shared-streams"));
    if shared_version > 0 {
        manifest
            .required_capabilities
            .push("props-shared-streams".into());
        for version in 2..=shared_version {
            manifest
                .required_capabilities
                .push(format!("props-shared-streams-v{version}"));
        }
    }
    for (name, record) in blobs {
        manifest.entries.push(PackageEntry {
            name: name.clone(),
            role: record.role,
            bytes: u64::try_from(record.bytes.len()).map_err(|e| e.to_string())?,
            sha256: record.sha256,
        });
        drop(records.insert(name, spool.add_bytes(&record.bytes)?));
    }
    manifest.entries.sort_by(|a, b| a.name.cmp(&b.name));
    drop(records.insert(
        "manifest.json".into(),
        spool.add_bytes(&manifest.to_json()?)?,
    ));
    Ok((manifest, records))
}

/// Exact atlas wire compaction is independent from prepared prop factoring.
fn factor_lightmap_constants(
    selected: &mut crate::engine::package::PackageReader<std::fs::File>,
    manifest: &mut crate::engine::package::Manifest,
    blobs: &mut super::BlobMap,
) -> Result<BTreeSet<String>, String> {
    let atlas_names: BTreeSet<String> = manifest
        .variants
        .iter()
        .filter_map(|variant| variant.entries.lightmaps.clone())
        .collect();
    let mut replaced_atlases = BTreeSet::new();
    for name in atlas_names {
        super::progress::check_cancelled()?;
        let bytes = selected.read_blob(&name, crate::engine::package::MAX_LIGHTMAP_ATLAS_BYTES)?;
        if !bytes.starts_with(b"PLC1") {
            continue;
        }
        super::progress::stage(format!("exact constant lightmap storage: {}", manifest.id));
        let repacked = crate::engine::package::compact_lightmaps::repack_constants(bytes)?;
        let replacement = super::insert_blob(blobs, repacked, ".lightmaps.pllc", "lightmaps");
        for variant in &mut manifest.variants {
            if variant.entries.lightmaps.as_deref() == Some(name.as_str()) {
                variant.entries.lightmaps = Some(replacement.clone());
            }
        }
        let _replaced = replaced_atlases.insert(name);
    }
    if !replaced_atlases.is_empty()
        && !manifest
            .required_capabilities
            .iter()
            .any(|capability| capability == "lightmaps-compact-v2")
    {
        manifest
            .required_capabilities
            .push("lightmaps-compact-v2".into());
    }
    Ok(replaced_atlases)
}

fn storage_report(
    request: &super::BuildRequest,
    started: std::time::Instant,
) -> Result<super::BuildReport, String> {
    let mut report = super::distribution::operation_report(request);
    report.bytes = std::fs::metadata(&request.out)
        .map_err(|e| e.to_string())?
        .len();
    report.millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
    report.reuse_reason =
        "All lighting states and exact decoded records retained; storage only".into();
    Ok(report)
}

/// Preserve the exact prepared record stream while sharing repeated model
/// data between placements and variants. Already-factored reusable records
/// retain their original identities.
pub(super) fn factor_prepared_props(
    variants: &mut [Variant],
    blobs: &mut BlobMap,
    destination: &std::path::Path,
    compact: bool,
) -> Result<(), String> {
    // Keep layout searches bounded; delivery spends level 19 only once at
    // publication, as the established compact storage migration does.
    factor_prepared_props_with_compression(
        variants,
        blobs,
        if compact { 9 } else { 6 },
        destination,
    )
}

fn factor_prepared_props_with_compression(
    variants: &mut [Variant],
    blobs: &mut BlobMap,
    compression: i64,
    destination: &std::path::Path,
) -> Result<(), String> {
    let names: BTreeSet<String> = variants
        .iter()
        .flat_map(|variant| {
            std::iter::once(variant.entries.props.clone()).chain(
                variant
                    .entries
                    .static_light_off
                    .as_ref()
                    .map(|state| state.props.clone()),
            )
        })
        .collect();
    let source_names: Vec<String> = names
        .into_iter()
        .filter(|name| {
            blobs
                .get(name)
                .is_some_and(|record| record.bytes.starts_with(b"PMP1"))
        })
        .collect();
    if source_names.is_empty() {
        return Ok(());
    }
    let records: Vec<&[u8]> = source_names
        .iter()
        .map(|name| {
            blobs
                .get(name)
                .map(|record| record.bytes.as_slice())
                .ok_or_else(|| "prepared prop record is missing".to_string())
        })
        .collect::<Result<_, _>>()?;
    let original_bytes = records
        .iter()
        .fold(0_usize, |total, bytes| total.saturating_add(bytes.len()));
    let (mut factored, shared_archive_bytes) = best_factoring(&records, compression, destination)?;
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
    let original_archive_bytes = compressed_entries_bytes(
        source_names
            .iter()
            .zip(&records)
            .map(|(name, bytes)| (name.as_str(), *bytes)),
        compression,
    )?;
    if shared_archive_bytes >= original_archive_bytes {
        return factored.cleanup();
    }
    // Selection no longer needs the complete originals. Retire them before
    // loading the winning segments, one bounded verified segment at a time.
    super::progress::stage("installing selected prepared props");
    drop(records);
    for original in &source_names {
        drop(blobs.remove(original));
    }
    for segment in factored.segments() {
        super::progress::check_cancelled()?;
        let bytes = segment.read_verified()?;
        let _name = insert_blob(blobs, bytes, ".props.shared", "props-shared");
    }
    for (original, recipe) in source_names
        .iter()
        .zip(std::mem::take(&mut factored.recipes))
    {
        let name = insert_blob(blobs, recipe, ".props.recipe", "props");
        for variant in variants.iter_mut() {
            if variant.entries.props == *original {
                variant.entries.props.clone_from(&name);
            }
            if let Some(state) = variant.entries.static_light_off.as_mut()
                && state.props == *original
            {
                state.props.clone_from(&name);
            }
        }
    }
    factored.cleanup()?;
    crate::engine::logging::info(format_args!(
        "[compiler] prepared props exact sharing: {original_bytes} -> {stored_bytes} raw bytes; {original_archive_bytes} -> {shared_archive_bytes} archive bytes including manifest allowance"
    ));
    Ok(())
}

/// Count both storage alternatives with the publication codec before choosing.
/// ZIP names, headers and directory entries are measured by the same writer;
/// a deliberately generous manifest allowance includes each replacement/new
/// entry plus variant references, the capability and JSON framing changes.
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
