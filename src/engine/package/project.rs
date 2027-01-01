//! Complete project distribution: shared prepared blobs and exact editable sources.
//! No extraction occurs while playing. A reader selects one virtual ordinary map.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{DependencyKind, Manifest, PackageReader, hash};
use crate::engine::project::{
    MANIFEST_NAME, ProjectFolder, ProjectManifest, ProjectPath, links::ProjectLinks,
};

mod snapshot;
pub use snapshot::snapshot;
pub(crate) use snapshot::{CapturedMembers, CapturedSources, SourceFiles};

pub const INDEX: &str = "project.json";
/// Revision 3 requires independent release and automatic Places target metadata.
/// Superseded development packages must be explicitly recompiled.
pub const PROJECT_FORMAT_VERSION: u32 = 3;
pub const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_THUMBNAIL_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectMap {
    pub id: String,
    /// Virtual ordinary package name -> shared content-addressed record.
    pub records: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectPackage {
    pub places_version: String,
    pub schema: String,
    pub package_format: u32,
    #[serde(deserialize_with = "deserialize_release_project")]
    pub project: ProjectManifest,
    pub levels: Vec<ProjectMap>,
    /// Exact source file bytes. Only declared levels/scripts/thumbnails are included.
    pub sources: BTreeMap<ProjectPath, String>,
}

// Editable sources may omit the initial release; compiled indexes must stamp it.
fn deserialize_release_project<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<ProjectManifest, D::Error> {
    use serde::de::Error as _;
    let raw = serde_json::Value::deserialize(deserializer)?;
    if raw.get("package_version").is_none() {
        return Err(D::Error::custom(
            "compiled project is missing package_version; recompile with places-editor compile",
        ));
    }
    serde_json::from_value(raw).map_err(D::Error::custom)
}

/// Reads the bounded index and verifies its complete archive namespace.
/// # Errors
/// Rejects unsupported versions, missing/extra/unsafe records or membership conflicts.
pub fn read_index<R: Read + Seek>(
    reader: &mut PackageReader<R>,
) -> Result<Option<ProjectPackage>, String> {
    let index = read_index_metadata(reader)?;
    if let Some(project) = &index {
        super::release::admit_places_version(&project.places_version)?;
    }
    Ok(index)
}

/// Keep the validated namespace from the initial size check even for a
/// large project. Structural inspection alone does not grant play permission.
pub(crate) fn indexed_reader<R: Read + Seek>(
    input: R,
) -> Result<(PackageReader<R>, Option<ProjectPackage>), String> {
    let (reader, project) = PackageReader::new_indexed(input).map_err(|error| error.to_string())?;
    if let Some(index) = &project {
        super::release::admit_places_version(&index.places_version)?;
    }
    Ok((reader, project))
}

/// Structural metadata only; grants no permission to decode or play a world.
pub(crate) fn read_index_metadata<R: Read + Seek>(
    reader: &mut PackageReader<R>,
) -> Result<Option<ProjectPackage>, String> {
    let _work = crate::engine::perf::workload::span("index", 1);
    if reader.has_view() || !reader.contains(INDEX) {
        return Ok(None);
    }
    let bytes = reader.read_entry(INDEX, super::MAX_MANIFEST_BYTES)?;
    crate::engine::project::check_editable_source(&bytes)?;
    let index: ProjectPackage = serde_json::from_slice(&bytes).map_err(|e| {
        format!("Invalid project package: {e}; recompile with places-editor compile")
    })?;
    if index.schema != "places-project-package" || index.package_format != PROJECT_FORMAT_VERSION {
        return Err(
            "Unsupported project package schema/version; recompile with places-editor compile"
                .into(),
        );
    }
    index.project.validate()?;
    if index.places_version.is_empty()
        || index.places_version.len() > 128
        || index.places_version.chars().any(char::is_control)
    {
        return Err("Invalid project Places target identity".into());
    }
    if index.levels.len() != index.project.levels.len()
        || index.sources.len() > 1024
        || index
            .sources
            .keys()
            .filter(|path| path.as_str().starts_with("scripts/"))
            .count()
            > 256
    {
        return Err("Project package membership/source count is invalid".into());
    }
    let mut expected = BTreeSet::from([INDEX.to_string()]);
    for (compiled, authored) in index.levels.iter().zip(&index.project.levels) {
        crate::engine::resources::checkpoint()?;
        if compiled.id != authored.id
            || compiled.records.len() > 512
            || !compiled.records.contains_key("manifest.json")
        {
            return Err("Project package level identity/record count is invalid".into());
        }
        let mut member_bytes = 0_u64;
        for (name, record) in &compiled.records {
            crate::engine::resources::checkpoint()?;
            if super::normalize_entry_name(name).as_deref() != Some(name.as_str()) {
                return Err("Unsafe virtual map entry".into());
            }
            member_bytes = member_bytes
                .checked_add(check_record(reader, record)?)
                .ok_or("Project member byte total overflows")?;
            if member_bytes > super::MAX_TOTAL_BYTES {
                return Err(format!(
                    "Project member '{}' exceeds the single-map byte limit",
                    compiled.id
                ));
            }
            let _inserted = expected.insert(record.clone());
        }
        validate_member_release(reader, &index, compiled)?;
    }
    let mut source_bytes = 0_u64;
    let mut paths = BTreeSet::new();
    for (path, record) in &index.sources {
        crate::engine::resources::checkpoint()?;
        if !paths.insert(path.as_str().to_ascii_lowercase()) {
            return Err("Case-conflicting project source paths".into());
        }
        let limit = source_limit(path)?;
        let size = reader.entry_size(record)?;
        source_bytes = source_bytes
            .checked_add(size)
            .ok_or("Project source byte total overflows")?;
        if size > limit || source_bytes > MAX_SOURCE_BYTES {
            return Err("Project source size limits exceeded".into());
        }
        let _size = check_record(reader, record)?;
        let _inserted = expected.insert(record.clone());
    }
    if expected.iter().ne(reader.names().iter())
        || !index.sources.keys().any(|p| p.as_str() == MANIFEST_NAME)
    {
        return Err("Project package contains undeclared or missing records".into());
    }
    let source_manifest = index
        .sources
        .iter()
        .find(|(path, _)| path.as_str() == MANIFEST_NAME)
        .map(|(_, record)| record)
        .ok_or("Missing editable manifest")?;
    if ProjectManifest::from_json(
        &reader.read_blob(source_manifest, crate::engine::project::MAX_MANIFEST_BYTES)?,
    )? != index.project
    {
        return Err("Editable manifest disagrees with project index".into());
    }
    Ok(Some(index))
}

impl ProjectPackage {
    pub(super) fn map_display_name(&self, id: &str) -> Option<&str> {
        self.project
            .levels
            .iter()
            .find(|level| level.id == id)
            .map(|level| level.display_name.as_str())
            .filter(|name| !name.trim().is_empty())
    }

    /// Whole-distribution identity, invariant under ZIP compression or ordering.
    /// # Errors
    /// Returns an index serialization error.
    pub fn descriptor(&self) -> Result<super::release::PackageDescriptor, String> {
        let bytes = crate::engine::canonical_json::canonical_json_bytes(self)?;
        Ok(super::release::PackageDescriptor {
            package_id: self.project.id.clone(),
            package_version: self.project.package_version,
            places_version: self.places_version.clone(),
            project: true,
            member_ids: self
                .project
                .levels
                .iter()
                .map(|level| level.id.clone())
                .collect(),
            content_hash: hash::sha256_hex(&bytes),
        })
    }
}

fn validate_member_release<R: Read + Seek>(
    reader: &mut PackageReader<R>,
    index: &ProjectPackage,
    compiled: &ProjectMap,
) -> Result<(), String> {
    let _work = crate::engine::perf::workload::span("release", 1);
    // Admit every member before discovery, selection or expensive preparation.
    // Reading by physical hash does not mutate the reader's selected view.
    let manifest_record = compiled
        .records
        .get("manifest.json")
        .ok_or("Missing member manifest")?;
    let manifest_bytes = reader.read_blob(manifest_record, super::MAX_MANIFEST_BYTES)?;
    let names: Vec<_> = compiled.records.keys().cloned().collect();
    let manifest = Manifest::from_json_metadata(&manifest_bytes, &names)?;
    if manifest.id != compiled.id
        || manifest.package_id != index.project.id
        || manifest.package_version != index.project.package_version
        || manifest.places_version != index.places_version
    {
        return Err(format!(
            "Project/member release identity disagrees in '{}'",
            compiled.id
        ));
    }
    // Bind every virtual declaration before trusting the shared physical scan.
    // That scan proves each physical payload matches its content-addressed name.
    for entry in &manifest.entries {
        crate::engine::resources::checkpoint()?;
        let physical = compiled
            .records
            .get(&entry.name)
            .ok_or_else(|| format!("Missing project member record '{}'", entry.name))?;
        if hash::sha256_from_blob_name(physical).as_deref() != Some(entry.sha256.as_str())
            || reader.entry_size(physical)? != entry.bytes
        {
            return Err(format!(
                "Project member '{}' record '{}' disagrees with its mapped blob",
                compiled.id, entry.name
            ));
        }
    }
    Ok(())
}

fn check_record<R: Read + Seek>(reader: &PackageReader<R>, name: &str) -> Result<u64, String> {
    if hash::sha256_from_blob_name(name).is_none() || !reader.contains(name) {
        return Err(format!("Invalid project blob: {name}"));
    }
    let size = reader.entry_size(name)?;
    if size > super::MAX_BINARY_BYTES {
        return Err(format!("Project blob exceeds entry limit: {name}"));
    }
    Ok(size)
}

pub(crate) fn select<R: Read + Seek>(
    reader: &mut PackageReader<R>,
    id: Option<&str>,
) -> Result<(), String> {
    if !reader.has_view()
        && let Some(index) = read_index(reader)?
    {
        let _member = select_index(reader, &index, id)?;
    }
    Ok(())
}

pub(crate) fn select_index<'a, R: Read + Seek>(
    reader: &mut PackageReader<R>,
    index: &'a ProjectPackage,
    id: Option<&str>,
) -> Result<&'a ProjectMap, String> {
    let selected = id.unwrap_or(&index.project.entry_level);
    let level = index
        .levels
        .iter()
        .find(|level| level.id == selected)
        .ok_or_else(|| format!("Project package has no level '{selected}'"))?;
    reader.select_view(
        level.records.clone(),
        index
            .project
            .levels
            .iter()
            .map(|record| record.id.clone())
            .collect(),
    );
    Ok(level)
}

/// Cheap discovery reads metadata only; it never loads other levels' semantics or geometry.
/// # Errors
/// Returns archive/index validation errors.
pub fn inspect(path: &Path) -> Result<Option<ProjectPackage>, String> {
    let file = super::archive::open_file(path)?;
    let mut reader = PackageReader::new(file).map_err(|e| e.to_string())?;
    read_index(&mut reader)
}

/// Reads only the project index and selected thumbnail blob; never prepares a world.
///
/// Entry-level image takes precedence over the package image. Other maps never
/// inherit the entry/package icon, keeping bundle menu associations explicit.
/// # Errors
/// Rejects unsafe/missing/corrupt blobs and invalid PNGs; callers may show fallback.
pub fn menu_thumbnail(
    path: &Path,
    level_id: &str,
) -> Result<Option<crate::engine::materials::RawImage>, String> {
    let (mut reader, index) = indexed_reader(super::archive::open_file(path)?)?;
    read_thumbnail(&mut reader, index.as_ref(), level_id)
}

pub(in crate::engine) fn read_thumbnail<R: Read + Seek>(
    reader: &mut PackageReader<R>,
    project: Option<&ProjectPackage>,
    level_id: &str,
) -> Result<Option<crate::engine::materials::RawImage>, String> {
    let Some(index) = project else {
        return Ok(None);
    };
    let level = index.project.level(Some(level_id))?;
    let selected = level.thumbnail.as_ref().or_else(|| {
        (level_id == index.project.entry_level)
            .then_some(index.project.thumbnail.as_ref())
            .flatten()
    });
    let Some(source) = selected else {
        return Ok(None);
    };
    source.require_role("thumbnails", "png")?;
    let blob = index
        .sources
        .get(source)
        .ok_or("Missing menu thumbnail source")?;
    let bytes = reader.read_blob(blob, MAX_THUMBNAIL_BYTES)?;
    decode_thumbnail(&bytes).map(Some)
}

/// Checks every record hash and each level's semantics without loading prepared worlds.
/// # Errors
/// Returns corrupt record, script, dependency or index errors.
pub fn validate(path: &Path, check: &impl Fn() -> Result<(), String>) -> Result<(), String> {
    let _scope = crate::engine::resources::admission_scope();
    let (mut reader, project_index) =
        PackageReader::new_indexed(super::archive::open_file(path)?).map_err(|e| e.to_string())?;
    if let Some(index) = &project_index {
        validate_contents(&mut reader, index, check)?;
    }
    Ok(())
}

pub(super) fn validate_contents<R: Read + Seek>(
    reader: &mut PackageReader<R>,
    index: &ProjectPackage,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    super::release::admit_places_version(&index.places_version)?;
    validate_sources(reader, index, SourceAdmission::Playable, check)?;
    verify_records(reader, check)
}

fn verify_records<R: Read + Seek>(
    reader: &mut PackageReader<R>,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    // The namespace is unique even when many members share a prepared record.
    for name in reader.names().to_vec() {
        check()?;
        if name != INDEX {
            let _verified = reader.copy_entry_to(
                &name,
                super::MAX_BINARY_BYTES,
                &mut std::io::sink(),
                check,
            )?;
        }
    }
    Ok(())
}

/// Editable recovery verifies ownership, records and sources without needing
/// to install the original playable world or load its model dependencies.
fn recovery_member<R: Read + Seek>(
    reader: &mut PackageReader<R>,
    index: &ProjectPackage,
    id: &str,
) -> Result<crate::engine::level::LevelDef, String> {
    let member = index
        .levels
        .iter()
        .find(|member| member.id == id)
        .ok_or("Missing compiled project member")?;
    let manifest_record = member
        .records
        .get("manifest.json")
        .ok_or("Missing member manifest")?;
    let names: Vec<_> = member.records.keys().cloned().collect();
    let manifest = Manifest::from_json_metadata(
        &reader.read_blob(manifest_record, super::MAX_MANIFEST_BYTES)?,
        &names,
    )?;
    if manifest
        .dependencies
        .iter()
        .any(|asset| asset.kind == DependencyKind::Embedded)
    {
        return Err(format!(
            "Package member '{id}' uses embedded assets that are not in its editable project. Original package kept. Use the original project and asset files to rebuild."
        ));
    }
    let record = member
        .records
        .get("semantics.json")
        .ok_or("Missing member semantics")?;
    let semantics = reader.read_blob(record, super::MAX_SEMANTICS_BYTES)?;
    let text = std::str::from_utf8(&semantics).map_err(|error| error.to_string())?;
    super::semantics::parse(text)
}

#[derive(Clone, Copy)]
enum SourceAdmission {
    Playable,
    EditorRecovery,
}

fn validate_sources<R: Read + Seek>(
    reader: &mut PackageReader<R>,
    index: &ProjectPackage,
    admission: SourceAdmission,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let mut files = BTreeMap::new();
    for (path, blob) in &index.sources {
        check()?;
        let bytes = reader.read_blob(blob, source_limit(path)?)?;
        if path.as_str().starts_with("thumbnails/") {
            validate_thumbnail(&bytes)?;
        }
        let _old = files.insert(path.as_str(), bytes);
    }
    let manifest_bytes = files
        .get(MANIFEST_NAME)
        .ok_or("Missing editable manifest")?;
    if ProjectManifest::from_json(manifest_bytes)? != index.project {
        return Err("Editable manifest disagrees with project index".into());
    }
    let mut expected = BTreeSet::from([MANIFEST_NAME.to_string()]);
    expected.extend(
        index
            .project
            .scripts
            .iter()
            .map(|path| path.as_str().to_string()),
    );
    expected.extend(
        index
            .project
            .thumbnail
            .iter()
            .map(|path| path.as_str().to_string()),
    );
    let mut links = ProjectLinks::default();
    for record in &index.project.levels {
        check()?;
        let bytes = files
            .get(record.source.as_str())
            .ok_or("Missing editable level")?;
        crate::engine::project::check_editable_source(bytes)?;
        let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
        let raw: serde_json::Value = super::semantics::decode(text)?;
        crate::engine::project::metadata::validate_raw(&raw)?;
        crate::engine::project::metadata::validate_drafts(&raw)?;
        let mut level = super::semantics::parse(text)?;
        crate::engine::loader::validate_level(&level)?;
        if level.id != record.id || !level.script_sources.is_empty() {
            return Err("Invalid editable level identity or inline script snapshots".into());
        }
        for destination in &level.transitions {
            let _declared = index.project.level(Some(destination))?;
        }
        links.record(&record.id, &level);
        let _inserted = expected.insert(record.source.as_str().to_string());
        validate_mode_source(&level, &files, &mut expected)?;
        expected.extend(
            record
                .thumbnail
                .iter()
                .map(|path| path.as_str().to_string()),
        );
        expected.extend(record.scripts.iter().map(|path| path.as_str().to_string()));
        let mut modules = BTreeSet::new();
        for path in index
            .project
            .scripts
            .iter()
            .chain(&record.scripts)
            .chain(&level.scripts)
        {
            let _module_inserted = expected.insert(path.as_str().to_string());
            if modules.insert(path.as_str()) {
                let source =
                    std::str::from_utf8(files.get(path.as_str()).ok_or("Missing editable script")?)
                        .map_err(|e| e.to_string())?;
                level
                    .script_sources
                    .push(crate::engine::scripting::ScriptSource {
                        path: path.clone(),
                        source: source.into(),
                    });
            }
        }
        crate::engine::scripting::check_level(&level)?;
        let compiled = match admission {
            SourceAdmission::Playable => {
                super::world::admit_project_member(reader, index, &record.id)?
            }
            SourceAdmission::EditorRecovery => recovery_member(reader, index, &record.id)?,
        };
        validate_runtime_rules(&compiled, &level)?;
    }
    links.validate(check)?;
    if expected
        .iter()
        .map(String::as_str)
        .ne(files.keys().copied())
    {
        return Err("Missing or undeclared editable source files".into());
    }
    Ok(())
}

fn validate_runtime_rules(
    compiled: &crate::engine::level::LevelDef,
    level: &crate::engine::level::LevelDef,
) -> Result<(), String> {
    if !crate::engine::level::zombie_horde::same_authored_links(compiled, level) {
        return Err(format!(
            "Editable/runtime Zombie Horde placement mismatch in '{}'",
            level.id
        ));
    }
    if crate::engine::game_mode::GameMode::from_level(compiled)
        != crate::engine::game_mode::GameMode::from_level(level)
        || compiled.game_mode != level.game_mode
        || compiled.prop_hunt != level.prop_hunt
        || compiled.script_sources != level.script_sources
        || compiled.scripts != level.scripts
        || compiled.transitions != level.transitions
        || compiled.name != level.name
        || compiled.author != level.author
        || compiled.presentation != level.presentation
    {
        return Err(format!(
            "Editable/runtime identity, script or transition mismatch in '{}'",
            level.id
        ));
    }
    Ok(())
}

fn validate_mode_source(
    level: &crate::engine::level::LevelDef,
    files: &BTreeMap<&str, Vec<u8>>,
    expected: &mut BTreeSet<String>,
) -> Result<(), String> {
    if level.game_mode.is_some() {
        let mode = crate::engine::game_mode::GameMode::from_level(level);
        let mode_path = mode.project_path()?;
        mode.verify_copy(
            files
                .get(mode_path.as_str())
                .ok_or("Missing map game-mode copy")?,
        )?;
        let _mode_inserted = expected.insert(mode_path.as_str().to_string());
    }
    Ok(())
}

fn source_limit(path: &ProjectPath) -> Result<u64, String> {
    if path.as_str() == MANIFEST_NAME {
        return Ok(crate::engine::project::MAX_MANIFEST_BYTES);
    }
    for (folder, extension, limit) in [
        ("levels", "json", crate::engine::level::MAX_LEVEL_JSON_BYTES),
        (
            "game_modes",
            "json",
            crate::engine::game_mode::MAX_MODE_BYTES,
        ),
        (
            "scripts",
            "luau",
            crate::engine::scripting::MAX_SOURCE_BYTES,
        ),
        ("thumbnails", "png", MAX_THUMBNAIL_BYTES),
    ] {
        if path.require_role(folder, extension).is_ok() {
            return Ok(limit);
        }
    }
    Err(format!(
        "Unsupported project source role: {}",
        path.as_str()
    ))
}

/// PNG thumbnail contract: landscape 16:9, RGB/RGBA8, at most 1280x720; no animation.
/// # Errors
/// Rejects malformed image data before any project is published.
pub fn validate_thumbnail(bytes: &[u8]) -> Result<(), String> {
    decode_thumbnail(bytes).map(|_image| ())
}

/// Decodes the thumbnail-specific PNG contract, independently of world texture limits.
/// # Errors
/// Rejects malformed/oversized pixels, unsafe formats and animation before use.
pub fn decode_thumbnail(bytes: &[u8]) -> Result<crate::engine::materials::RawImage, String> {
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_THUMBNAIL_BYTES {
        return Err("Thumbnail exceeds 4 MiB".into());
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_limits(png::Limits {
        bytes: 8 * 1024 * 1024,
    });
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("Invalid thumbnail PNG: {e}"))?;
    let info = reader.info();
    if info.width == 0
        || info.height == 0
        || info.width > 1280
        || info.height > 720
        || info.width.saturating_mul(9) != info.height.saturating_mul(16)
        || info.bit_depth != png::BitDepth::Eight
        || !matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba)
        || info.animation_control.is_some()
    {
        return Err("Thumbnail must be a 16:9 RGB/RGBA8 PNG, maximum 1280x720".into());
    }
    let (width, height) = (info.width, info.height);
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or("Thumbnail decode size overflow")?
    ];
    let frame = reader
        .next_frame(&mut pixels)
        .map_err(|e| format!("Invalid thumbnail pixels: {e}"))?;
    pixels.truncate(frame.buffer_size());
    let rgba = if frame.color_type == png::ColorType::Rgba {
        pixels
    } else {
        pixels
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|pixel| pixel.iter().copied().chain(std::iter::once(255)))
            .collect()
    };
    reader
        .finish()
        .map_err(|e| format!("Invalid thumbnail end: {e}"))?;
    Ok(crate::engine::materials::RawImage::new(width, height, rgba))
}

/// Recovers exact authored bytes into a newly reserved directory. Existing paths are refused.
/// Each file is confined, bounded and hash checked; failures remove only this operation's staging.
/// # Errors
/// Returns invalid archive/source errors, cancellation or destination conflicts.
pub fn recover(
    source: &Path,
    target: &Path,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    recover_inner(source, target, check, SourceAdmission::Playable).map(drop)
}

/// In-process receipts for the temporary, editable copy of a package.
/// Stamps are captured on the writer handles and never serialized.
#[derive(Clone, Debug)]
pub(crate) struct RecoveredSource {
    pub(crate) path: ProjectPath,
    pub(crate) size: u64,
    pub(crate) digest: String,
    pub(crate) stamp: super::world::PackageFileIdentity,
}

pub(crate) struct Recovery {
    pub(crate) fingerprint: String,
    pub(crate) sources: Vec<RecoveredSource>,
}

pub(crate) fn recover_for_editor(
    source: &Path,
    target: &Path,
    check: &impl Fn() -> Result<(), String>,
) -> Result<Recovery, String> {
    recover_inner(source, target, check, SourceAdmission::EditorRecovery)
}

/// Suggest a folder using the same bounded source metadata as Open Package.
/// Recovery stages the archive and rechecks all sources and records before
/// publishing anything, even if the selected file changed after this read.
pub(crate) fn recovery_project_id(path: &Path) -> Result<String, String> {
    let (_, project_index) = PackageReader::new_indexed(super::archive::open_file(path)?)
        .map_err(|error| error.to_string())?;
    let index = project_index.ok_or("Compiled single maps have no editable sources. Open the original JSON or project, or use a package exported with sources.")?;
    super::release::admit_places_version(&index.places_version)?;
    Ok(index.project.id)
}

/// A previously recovered editor package is identified by its validated index.
/// The compiler independently guards the entire destination through publication.
pub(crate) fn editor_package_index(
    path: &Path,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(ProjectPackage, String), String> {
    let (mut reader, project_index) =
        PackageReader::new_indexed(super::archive::open_file(path)?).map_err(|e| e.to_string())?;
    let index = project_index.ok_or("The opened project package no longer exists at this path")?;
    super::release::admit_places_version(&index.places_version)?;
    verify_records(&mut reader, check)?;
    Ok((index, index_fingerprint(&mut reader)?))
}

pub(crate) fn index_fingerprint<R: Read + Seek>(
    reader: &mut PackageReader<R>,
) -> Result<String, String> {
    Ok(hash::sha256_hex(
        &reader.read_entry(INDEX, super::MAX_MANIFEST_BYTES)?,
    ))
}

fn recover_inner(
    source: &Path,
    target: &Path,
    check: &impl Fn() -> Result<(), String>,
    admission: SourceAdmission,
) -> Result<Recovery, String> {
    let _scope = crate::engine::resources::admission_scope();
    crate::engine::progress::stage("validating complete project archive");
    check()?;
    let destination = recovery_destination(target)?;
    let input = super::archive::open_file(source)?;
    let source_id = super::world::PackageFileIdentity::from_file(&input)?;
    let staging = super::archive::OwnedStaging::reserve_recovery(&destination)?;
    let result = (|| {
        let staged = staging.path()?.join(".recovery-package");
        let (mut file, identity) = stage_package(input, &staging, &staged, check)?;
        let (mut reader, project_index) =
            PackageReader::new_indexed(&mut file).map_err(|error| error.to_string())?;
        let Some(index) = project_index else {
            if reader.contains("manifest.json") {
                let names = reader.names().to_vec();
                let manifest = reader.read_entry("manifest.json", super::MAX_MANIFEST_BYTES)?;
                drop(Manifest::from_json_metadata(&manifest, &names)?);
                return Err("This .placesmap is a compiled single map without editable sources. Open its original JSON or project folder, or use a package made with Export complete project.".into());
            }
            return Err("Not a Places map package (missing project and map manifests)".into());
        };
        super::release::admit_places_version(&index.places_version)?;
        validate_sources(&mut reader, &index, admission, check)?;
        verify_records(&mut reader, check)?;
        let fingerprint = index_fingerprint(&mut reader)?;
        let sources = recover_sources(&mut reader, &index, &staging, check)?;
        drop(reader);
        staging.check()?;
        let _identity = super::archive::temporary_identity(&staged, &file)?;
        drop(file);
        staging.remove_file(&staged)?;

        crate::engine::progress::stage("confirming source package and recovery destination");
        let mut named = super::archive::open_file(source)?;
        if super::world::PackageFileIdentity::from_file(&named)? != source_id {
            return Err(
                "Source package was replaced during recovery. Reopen it before retrying.".into(),
            );
        }
        let current = super::archive::copy_bounded(
            &mut named,
            &mut std::io::sink(),
            identity.0,
            super::archive::MAX_PROJECT_TRANSPORT_BYTES,
            check,
        )?;
        if current != identity || super::world::PackageFileIdentity::from_file(&named)? != source_id
        {
            return Err(
                "Source package changed during recovery. Reopen it before retrying.".into(),
            );
        }
        verify_recovery(&index, staging.path()?, check)?;
        staging.check_recovery(check)?;
        if recovery_destination(target)? != destination {
            return Err("Recovery destination changed during import".into());
        }
        crate::engine::progress::stage("publishing recovered source project");
        let owned = staging.path()?;
        source_id.check_named(source)?;
        check()?;
        super::archive::rename_noreplace(owned, &destination)
            .map_err(|error| format!("Could not publish recovered project: {error}"))?;
        Ok(Recovery {
            fingerprint,
            sources,
        })
    })();
    result.map_err(|error| {
        match staging
            .cleanup()
            .inspect_err(|_| crate::engine::progress::cleanup_incomplete())
        {
            Ok(()) => error,
            Err(cleanup) => format!(
                "{error}; recovery staging cleanup {}: {cleanup}",
                staging.display()
            ),
        }
    })
}

fn recovery_destination(target: &Path) -> Result<std::path::PathBuf, String> {
    match target.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("Cannot inspect recovery destination: {error}")),
        Ok(_) => return Err("Recovery destination already exists; choose a new folder".into()),
    }
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory = fs::canonicalize(parent).map_err(|error| error.to_string())?;
    Ok(directory.join(
        target
            .file_name()
            .ok_or("Recovery destination requires a folder name")?,
    ))
}

fn recover_sources<R: Read + Seek>(
    reader: &mut PackageReader<R>,
    index: &ProjectPackage,
    staging: &super::archive::OwnedStaging,
    check: &impl Fn() -> Result<(), String>,
) -> Result<Vec<RecoveredSource>, String> {
    let mut sources = Vec::with_capacity(index.sources.len());
    let work = crate::engine::progress::Work::start(
        "Recovering editable sources",
        index.sources.len(),
        "files",
    );
    let mut total = 0_u64;
    for (path, blob) in &index.sources {
        check()?;
        let limit = source_limit(path)?;
        let relative = Path::new(path.as_str());
        staging.create_directories(relative.parent().ok_or("Source has no parent")?)?;
        let destination = staging.path()?.join(relative);
        let mut output = staging.create_file(&destination)?;
        let (bytes, digest) = reader.copy_entry_to(blob, limit, &mut output, check)?;
        total = total.saturating_add(bytes);
        if total > MAX_SOURCE_BYTES {
            return Err("Editable project sources exceed 64 MiB".into());
        }
        output.sync_all().map_err(|error| error.to_string())?;
        staging.seal(&destination, &output)?;
        sources.push(RecoveredSource {
            path: path.clone(),
            size: bytes,
            digest,
            stamp: super::world::PackageFileIdentity::from_file(&output)?,
        });
        work.advance(1);
    }
    work.finish();
    Ok(sources)
}

fn verify_recovery(
    index: &ProjectPackage,
    temporary: &Path,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let project = ProjectFolder::open(temporary)?;
    if project.manifest() != &index.project {
        return Err("Recovery manifest disagrees with project index".into());
    }
    let files = snapshot(&project, check)?;
    if files.keys().ne(index.sources.keys()) {
        return Err("Recovery has missing or undeclared source files".into());
    }
    for (path, bytes) in files {
        check()?;
        let expected = index
            .sources
            .get(&path)
            .and_then(|name| hash::sha256_from_blob_name(name))
            .ok_or("Invalid recovered source identity")?;
        if hash::sha256_checked(&bytes)? != expected {
            return Err(format!(
                "Recovered source '{}' changed during import",
                path.as_str()
            ));
        }
    }
    Ok(())
}

/// Copy once through a hard transport cap. Verify and recover exclusively from
/// that open handle, then compare the source bytes again immediately before commit.
fn stage_package(
    input: fs::File,
    staging: &super::archive::OwnedStaging,
    target: &Path,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(fs::File, (u64, String)), String> {
    let declared = input.metadata().map_err(|error| error.to_string())?.len();
    let mut output = staging.create_file(target)?;
    let identity = super::archive::copy_bounded(
        input,
        &mut output,
        declared,
        super::archive::MAX_PROJECT_TRANSPORT_BYTES,
        check,
    )?;
    output.sync_all().map_err(|error| error.to_string())?;
    output.rewind().map_err(|error| error.to_string())?;
    staging.seal(target, &output)?;
    Ok((output, identity))
}
