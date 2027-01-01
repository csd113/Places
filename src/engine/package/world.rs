//! Player-side compiled package loading.
//!
//! The player opens a package, reads its manifest and validated semantics once
//! for discovery and material resolution. Every preset installs the same
//! geometry, collision and navigation. Lighting is evaluated by the renderer.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use crate::engine::assets::AssetCatalog;
use crate::engine::level::LevelDef;
use crate::engine::loader::PropCatalog;
use crate::engine::package::collision::CompiledCollision;
use crate::engine::package::{MAX_SEMANTICS_BYTES, Manifest, PackageReader};
use crate::engine::render::{LevelMesh, PropMeshBatch};

pub(crate) mod prepared;

#[cfg(windows)]
pub(crate) mod windows_identity;

use super::catalog_inputs::BuildInputs;

/// The part of a package a discovery or material pass needs: the manifest and
/// the validated semantic level.
#[derive(Clone, Debug)]
pub struct OpenedPackage {
    /// Optional authored display title for this exact member in its project.
    pub project_map_name: Option<String>,
    /// Declared project identity from the same selected archive handle.
    pub project_id: Option<String>,
    /// Package manifest.
    pub manifest: Manifest,
    /// Validated, authoring-prepared level semantics.
    pub level: LevelDef,
}

/// The admitted member and its installed catalog live only for this request.
/// The two CPU branches borrow this same snapshot, and the record branch
/// alone owns the reader for the duration of the verified file borrow.
pub(crate) struct PlayInputs {
    revision: PackageRevision,
    opened: OpenedPackage,
    catalog: Arc<PropCatalog>,
    verified: super::dependencies::VerifiedInputs,
}

/// Renderer-independent world decoded for installation.
pub struct LoadedWorld {
    /// Prepared static geometry.
    pub mesh: LevelMesh,
    /// Prepared static prop batches, with textures attached from the catalog
    /// models the manifest identifies.
    pub props: Vec<PropMeshBatch>,
    /// Compiled static collision.
    pub collision: CompiledCollision,
    /// Prepared navigation grid.
    pub navigation: crate::engine::package::navigation::NavGrid,
}

/// Private decode result retains the navigation witness and the exact
/// mounts used by canonical sharing. Detached readers can lack semantics.
pub(crate) struct WorldRecords {
    pub(crate) mesh: LevelMesh,
    pub(crate) props: Vec<PropMeshBatch>,
    pub(crate) collision: CompiledCollision,
    pub(crate) navigation: super::navigation::ValidatedGrid,
    pub(crate) placement: Option<crate::engine::lighting::FixturePlacement>,
}

/// Opens a package and reads its manifest and semantics.
///
/// # Errors
///
/// Returns an error when the archive, manifest, semantics or level validation
/// fails, or a declared semantics/resource hash does not match the manifest.
pub fn open(path: &Path) -> Result<OpenedPackage, String> {
    let file = super::archive::open_file(path)?;
    open_reader(PackageReader::new(file).map_err(|error| error.to_string())?)
}

/// Discovery validates semantics/dependencies and captures project metadata on
/// the same archive handle. The receipt never authorizes a later world load.
pub(crate) fn discover(path: &Path) -> Result<DiscoveredPackage, String> {
    discover_reader(super::archive::open_file(path)?)
}

pub(crate) type DiscoveredPackage = (
    OpenedPackage,
    Option<super::project::ProjectPackage>,
    String,
);

fn discover_reader(file: impl std::io::Read + std::io::Seek) -> Result<DiscoveredPackage, String> {
    let (mut reader, project) = super::project::indexed_reader(file)?;
    if let Some(index) = &project {
        let _member = super::project::select_index(&mut reader, index, None)?;
    }
    let opened = open_reader(reader)?;
    let identity = metadata_identity(&opened.manifest, project.as_ref())?;
    Ok((opened, project, identity))
}

/// Binds a retained catalog row to the same file handle that supplied its metadata.
pub(crate) fn discover_retained(
    mut file: File,
) -> Result<(DiscoveredPackage, Arc<PackageFileIdentity>), String> {
    let before = PackageFileIdentity::from_file(&file)?;
    let discovered = discover_reader(&mut file)?;
    if before != PackageFileIdentity::from_file(&file)? {
        return Err(revision_changed());
    }
    Ok((discovered, Arc::new(before)))
}

/// Fresh metadata identity; no path/size/timestamp validity assumption. The
/// complete index includes thumbnail hashes and project/member descriptions.
/// Read the default manifest and all visible cards from one checked
/// namespace. The returned stamp covers both metadata and thumbnail bytes.
pub(in crate::engine) fn read_cards<T>(
    entry: &crate::engine::loader::LevelEntry,
    known: Option<&str>,
    read: impl FnOnce(&mut PackageReader<&mut File>, DiscoveredCard) -> T,
) -> Result<(T, PackageFileIdentity), String> {
    read_package_file(&entry.path, entry.retained_file.as_deref(), |file| {
        let (mut reader, project) = super::project::indexed_reader(file)?;
        if let Some(index) = &project {
            let _member = super::project::select_index(&mut reader, index, None)?;
        }
        let manifest = read_manifest(&mut reader)?;
        let identity = metadata_identity(&manifest, project.as_ref())?;
        // Only reuse an already admitted receipt for this exact metadata.
        if known != Some(identity.as_str()) {
            let root = crate::engine::assets::resolve_asset_root();
            let _admitted = open_reader_with_asset_root(&mut reader, root.as_deref())?;
        }
        Ok(read(
            &mut reader,
            DiscoveredCard {
                identity,
                project,
                version: manifest.package_version,
            },
        ))
    })
}

pub(in crate::engine) struct DiscoveredCard {
    pub identity: String,
    pub project: Option<super::project::ProjectPackage>,
    pub version: super::release::ReleaseVersion,
}

fn metadata_identity(
    manifest: &Manifest,
    project: Option<&super::project::ProjectPackage>,
) -> Result<String, String> {
    let bytes = serde_json::to_vec(&(manifest, project)).map_err(|error| error.to_string())?;
    Ok(super::hash::sha256_hex(&bytes))
}

/// Opens only the explicitly selected level in a project package.
/// # Errors
/// Returns package validation errors or an undeclared identity.
pub fn open_level(path: &Path, id: &str) -> Result<OpenedPackage, String> {
    let file = super::archive::open_file(path)?;
    let reader = PackageReader::new(file).map_err(|e| e.to_string())?;
    open_selected(reader, id)
}

pub(crate) fn open_level_file(file: &mut File, id: &str) -> Result<OpenedPackage, String> {
    use std::io::Seek as _;
    file.rewind().map_err(|error| error.to_string())?;
    open_selected(
        PackageReader::new(file).map_err(|error| error.to_string())?,
        id,
    )
}

fn open_selected<R: std::io::Read + std::io::Seek>(
    reader: PackageReader<R>,
    id: &str,
) -> Result<OpenedPackage, String> {
    open_selected_with_catalog(reader, id).map(|(opened, _)| opened)
}

fn open_selected_with_catalog<R: std::io::Read + std::io::Seek>(
    mut reader: PackageReader<R>,
    id: &str,
) -> Result<(OpenedPackage, AssetCatalog), String> {
    let project = super::project::read_index(&mut reader)?;
    admit_selected(&mut reader, project, id, None)
}

struct PlayCapture<'a> {
    verified: super::dependencies::VerifiedInputs,
    recordings: Option<&'a mut crate::engine::audio::RecordingPlan>,
}

impl PlayCapture<'_> {
    fn dependencies(
        &mut self,
        manifest: &Manifest,
        root: Option<&Path>,
        level: &LevelDef,
    ) -> Result<(), String> {
        check_dependencies(manifest, root, Some(&mut self.verified))?;
        if let Some(assets) = root {
            let selected = crate::engine::audio::LevelAudio::from(level);
            if let Some(recordings) = self.recordings.as_mut() {
                recordings.prepare(selected, assets, &self.verified)?;
            } else {
                selected.validate(assets)?;
            }
        }
        Ok(())
    }
}

fn admit_selected<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    project: Option<super::project::ProjectPackage>,
    id: &str,
    capture: Option<&mut PlayCapture<'_>>,
) -> Result<(OpenedPackage, AssetCatalog), String> {
    if let Some(index) = &project {
        let _member = super::project::select_index(reader, index, Some(id))?;
    }
    let project_map_name = project
        .as_ref()
        .and_then(|index| index.map_display_name(id))
        .map(str::to_owned);
    let project_id = project.map(|index| index.project.id);
    let root = crate::engine::assets::resolve_asset_root();
    let (mut opened, catalog) = admit_reader(reader, root.as_deref(), capture)?;
    opened.project_id = project_id;
    opened.project_map_name = project_map_name;
    if opened.level.id != id {
        return Err(format!("Package does not contain requested level '{id}'"));
    }
    Ok((opened, catalog))
}

/// Opens an in-memory package for import and compiler controls.
///
/// # Errors
///
/// Returns the same errors as [`open`].
pub fn open_bytes(bytes: &[u8]) -> Result<OpenedPackage, String> {
    open_reader(package_reader(bytes)?)
}

/// Streams every declared ordinary payload before transactional import.
/// Project imports additionally validate all editable sources and member semantics.
/// # Errors
/// Rejects payload hash/length disagreement without allocating prepared worlds.
pub(crate) fn validate_import(path: &Path) -> Result<(), String> {
    validate_import_file(&mut super::archive::open_file(path)?)
}

pub(crate) fn validate_import_file(file: &mut File) -> Result<(), String> {
    use std::io::Seek as _;
    let _scope = crate::engine::resources::admission_scope();
    file.rewind().map_err(|error| error.to_string())?;
    let (mut reader, project_index) =
        PackageReader::new_indexed(file).map_err(|error| error.to_string())?;
    if let Some(index) = &project_index {
        return super::project::validate_contents(
            &mut reader,
            index,
            &crate::engine::resources::checkpoint,
        );
    }
    let manifest = read_manifest(&mut reader)?;
    for entry in &manifest.entries {
        let (bytes, digest) = reader.copy_entry_to(
            &entry.name,
            entry.read_limit(),
            &mut std::io::sink(),
            &|| crate::engine::resources::checkpoint(),
        )?;
        if bytes != entry.bytes || digest != entry.sha256 {
            return Err(format!(
                "Imported record '{}' disagrees with its manifest",
                entry.name
            ));
        }
    }
    Ok(())
}

fn package_reader(bytes: &[u8]) -> Result<PackageReader<std::io::Cursor<&[u8]>>, String> {
    PackageReader::new(std::io::Cursor::new(bytes)).map_err(|error| error.to_string())
}

fn open_reader<R: std::io::Read + std::io::Seek>(
    mut reader: PackageReader<R>,
) -> Result<OpenedPackage, String> {
    let root = crate::engine::assets::resolve_asset_root();
    open_reader_with_asset_root(&mut reader, root.as_deref()).map(|(opened, _)| opened)
}

pub(super) fn admit_project_member<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    index: &super::project::ProjectPackage,
    id: &str,
) -> Result<LevelDef, String> {
    let root = crate::engine::assets::resolve_asset_root();
    let (opened, _) = reader.with_project_member(index, id, |member| {
        open_reader_with_asset_root(member, root.as_deref())
    })?;
    if opened.level.id != id {
        return Err(format!("Package does not contain requested level '{id}'"));
    }
    Ok(opened.level)
}

fn open_reader_with_asset_root<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    root: Option<&Path>,
) -> Result<(OpenedPackage, AssetCatalog), String> {
    admit_reader(reader, root, None)
}

fn admit_reader<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    root: Option<&Path>,
    capture: Option<&mut PlayCapture<'_>>,
) -> Result<(OpenedPackage, AssetCatalog), String> {
    let _work = crate::engine::perf::workload::span("admission", 1);
    // CLI import and menu discovery need the same admission as worker loads.
    let _scope = crate::engine::resources::admission_scope();
    let manifest = read_manifest(reader)?;
    let level = read_semantic_level(reader, &manifest)?;
    if capture.is_some() {
        // Only PlayInputs::read selects this path. Rigs need the catalog
        // closure and verified dependencies below before they can be built.
        validate_transitions(&level, |id| reader.permits_project_level(id))?;
        validate_member_with(
            &manifest,
            &level,
            crate::engine::loader::validate_play_layout,
        )?;
    } else {
        validate_semantics(reader, &manifest, &level)?;
    }
    let catalog = check_catalog_build_input(reader, &manifest, &level, root)?;
    if let Some(inputs) = capture {
        inputs.dependencies(&manifest, root, &level)?;
    } else {
        check_dependencies(&manifest, root, None)?;
        if let Some(assets) = root {
            crate::engine::audio::LevelAudio::from(&level).validate(assets)?;
        }
    }
    Ok((
        OpenedPackage {
            project_id: None,
            project_map_name: None,
            manifest,
            level,
        },
        catalog,
    ))
}

/// Reads the bounded, typed semantics used for native package admission.
pub(crate) fn read_semantic_level<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    manifest: &Manifest,
) -> Result<LevelDef, String> {
    let _scope = crate::engine::resources::admission_scope();
    let semantics = read_named_entry(reader, manifest, "semantics.json", MAX_SEMANTICS_BYTES)?;
    let text = std::str::from_utf8(&semantics)
        .map_err(|error| format!("semantics.json is not UTF-8: {error}"))?;
    super::semantics::parse(text)
        .map_err(|error| format!("package semantics are not valid: {error}"))
}

pub(crate) fn validate_semantics<R: std::io::Read + std::io::Seek>(
    reader: &PackageReader<R>,
    manifest: &Manifest,
    level: &LevelDef,
) -> Result<(), String> {
    validate_semantics_for_project(manifest, level, |id| reader.permits_project_level(id))
}

/// Shared compiler/player semantic admission, including package-only ownership
/// and capability contracts that ordinary editable level validation cannot know.
pub(crate) fn validate_semantics_for_project(
    manifest: &Manifest,
    level: &LevelDef,
    permits_project_level: impl Fn(&str) -> bool,
) -> Result<(), String> {
    validate_transitions(level, permits_project_level)?;
    validate_member_semantics(manifest, level)
}

fn validate_transitions(
    level: &LevelDef,
    permits_project_level: impl Fn(&str) -> bool,
) -> Result<(), String> {
    if level
        .transitions
        .iter()
        .any(|id| !permits_project_level(id))
    {
        return Err("Level transitions require the complete project package and project-transitions-v1 capability; use Export complete project".into());
    }
    Ok(())
}

/// Compiler reuse also checks a detached member before its siblings are
/// assembled. Only the enclosing project can admit transition destinations.
pub(crate) fn validate_member_semantics(
    manifest: &Manifest,
    level: &LevelDef,
) -> Result<(), String> {
    validate_member_with(manifest, level, crate::engine::loader::validate_level)
}

fn validate_member_with(
    manifest: &Manifest,
    level: &LevelDef,
    validate: impl FnOnce(&LevelDef) -> Result<(), String>,
) -> Result<(), String> {
    use crate::engine::level::zombie_horde;
    if manifest.id != level.id {
        return Err("Package manifest and semantic level IDs disagree".into());
    }
    if manifest.presentation != level.presentation {
        return Err(
            "Package manifest and semantic map disagree on presentation locks; recompile this package"
                .into(),
        );
    }
    if !level.transitions.is_empty()
        && !manifest
            .required_capabilities
            .iter()
            .any(|capability| capability == "project-transitions-v1")
    {
        return Err("Level transitions require the complete project package and project-transitions-v1 capability; use Export project or Build+Play".into());
    }
    validate(level)?;
    super::dependencies::validate_audio(level, &manifest.dependencies)?;
    level.check_prepared_decals()?;
    zombie_horde::validate_playable(level)?;
    crate::engine::game_mode::validate_playable(level)?;
    zombie_horde::validate_zombie_dependencies(level, &manifest.dependencies)
        .map_err(|error| format!("{error}; rebuild this package"))?;
    if zombie_horde::has_boards(level)
        && !manifest.dependencies.iter().any(|asset| {
            asset.kind == super::manifest::DependencyKind::Model
                && asset.path == zombie_horde::BOARD_MODEL_PATH
        })
    {
        return Err("Zombie Horde package is missing its barricade board model dependency".into());
    }
    if crate::engine::props::extractor_hood::present(level) {
        use crate::engine::props::extractor_hood::{BODY_PATH, DUCT_PATH};
        for path in [BODY_PATH, DUCT_PATH] {
            if !manifest.dependencies.iter().any(|asset| {
                asset.kind == super::manifest::DependencyKind::Model && asset.path == path
            }) {
                return Err(format!(
                    "Extractor hood package is missing model dependency '{path}'"
                ));
            }
        }
    }
    if crate::engine::electrical_panel::present(level) {
        for path in crate::engine::electrical_panel::asset_paths() {
            if !manifest.dependencies.iter().any(|asset| {
                asset.kind == super::manifest::DependencyKind::Model && asset.path == path
            }) {
                return Err(format!(
                    "Electrical panel package is missing model dependency '{path}'"
                ));
            }
        }
    }
    if (level.saving || crate::engine::loader::validation_has_checkpoints(level))
        && !manifest
            .required_capabilities
            .iter()
            .any(|capability| capability == "gameplay-checkpoints-v1")
    {
        return Err(
            "Gameplay checkpoints require gameplay-checkpoints-v1; rebuild this package".into(),
        );
    }
    if level.props.iter().any(|prop| prop.animated_door.is_some())
        && !manifest
            .required_capabilities
            .iter()
            .any(|capability| capability == "animated-door-v1")
    {
        return Err("Animated solid mechanisms require animated-door-v1 capability".into());
    }
    if crate::engine::escalator::requires_fit_capability(level)
        && !manifest
            .required_capabilities
            .iter()
            .any(|capability| capability == crate::engine::escalator::CAPABILITY)
    {
        return Err(
            "Custom escalators require escalator-fit-v1 capability; rebuild this package".into(),
        );
    }
    validate_required_capabilities(level, manifest)?;
    validate_shadow_only(level, manifest)?;
    validate_item_receipts(level, manifest)?;
    crate::engine::scripting::validate_package_sources(level, &manifest.required_capabilities)
}

/// Hidden entities must never silently become visible on an older player.
pub(crate) fn validate_shadow_only(level: &LevelDef, manifest: &Manifest) -> Result<(), String> {
    if level.has_shadow_only_entities()
        && !manifest
            .required_capabilities
            .iter()
            .any(|capability| capability == "shadow-only-v1")
    {
        return Err("Shadow-only entities require shadow-only-v1 capability".into());
    }
    Ok(())
}

/// Nondefault receipt policies must never be ignored by an older host.
pub(crate) fn validate_item_receipts(level: &LevelDef, manifest: &Manifest) -> Result<(), String> {
    if level
        .volumes
        .iter()
        .any(|volume| volume.item_receipt != crate::engine::level::ItemReceiptDef::Overlap)
        && !manifest
            .required_capabilities
            .iter()
            .any(|capability| capability == "item-receipts-v1")
    {
        return Err("Centre/settled item receipts require item-receipts-v1 capability".into());
    }
    Ok(())
}

/// Match the prepared catalog closure before admitting an installed world.
fn check_catalog_build_input<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    manifest: &Manifest,
    level: &LevelDef,
    root: Option<&Path>,
) -> Result<AssetCatalog, String> {
    const NAME: &str = BuildInputs::ENTRY;
    let entry = manifest
        .entry(NAME)
        .ok_or("Package lacks compiler provenance. Rebuild with Places Editor.")?;
    if entry.role != "compiler-inputs" || entry.bytes > crate::engine::package::MAX_MANIFEST_BYTES {
        return Err(format!(
            "package '{NAME}' has an invalid role or declared size"
        ));
    }
    let bytes = read_named_entry(
        reader,
        manifest,
        NAME,
        crate::engine::package::MAX_MANIFEST_BYTES,
    )?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != entry.bytes {
        return Err(format!(
            "package '{NAME}' length does not match its declared size"
        ));
    }
    let inputs = BuildInputs::decode(&bytes)?;
    let Some(installed_root) = root else {
        return Err("Package requires installed catalog.json for provenance verification; install the complete payload or set PLACES_ASSET_ROOT".into());
    };
    let catalog_bytes = crate::engine::project::read_bounded_file(
        &installed_root.join("catalog.json"),
        u64::try_from(crate::engine::assets::MAX_CATALOG_JSON_BYTES)
            .map_err(|error| error.to_string())?,
    )?;
    inputs
        .catalog_inputs
        .verified_catalog(level, &catalog_bytes)?
        .ok_or_else(|| {
            "Referenced catalog definitions changed. Rebuild this level with Places Editor.".into()
        })
}

fn installed_catalog(
    catalog: AssetCatalog,
    asset_root: Option<&Path>,
) -> Result<PropCatalog, String> {
    let root = asset_root.ok_or("Missing installed catalog root")?;
    PropCatalog::from_installed_catalog(&root.join("catalog.json"), catalog)
        .ok_or_else(|| "Could not resolve gameplay assets in the installed catalog".into())
}

/// Enforces the declared dependency identities before a package is used.
///
/// With an installed asset bundle, a declared model or texture must exist with
/// exactly the recorded size and SHA-256. The digest streams once during this
/// package-open pass; frame rendering never rehashes assets. A substituted or
/// resized resource is a load error naming the dependency. Required external
/// dependencies cannot be bypassed by running without an asset root.
fn check_dependencies(
    manifest: &Manifest,
    root: Option<&Path>,
    mut capture: Option<&mut super::dependencies::VerifiedInputs>,
) -> Result<(), String> {
    let Some(installed_root) = root else {
        return if manifest
            .dependencies
            .iter()
            .any(|dependency| dependency.kind != crate::engine::package::DependencyKind::Embedded)
        {
            Err("Package requires installed assets for dependency verification; install the complete payload or set PLACES_ASSET_ROOT".into())
        } else {
            Ok(())
        };
    };
    for dependency in &manifest.dependencies {
        crate::engine::resources::checkpoint()?;
        if dependency.kind == crate::engine::package::DependencyKind::Embedded {
            continue;
        }
        super::dependencies::validate_with(installed_root, dependency, capture.as_deref_mut())?;
    }
    Ok(())
}

/// Reads only the manifest of a package, verifying its structure and hashes.
///
/// # Errors
///
/// Returns an error when the archive cannot be opened or the manifest is
/// malformed.
pub fn inspect(path: &Path) -> Result<Manifest, String> {
    let file = super::archive::open_file(path)?;
    let mut reader = PackageReader::new(file).map_err(|error| error.to_string())?;
    read_manifest(&mut reader)
}

/// Reads only the explicitly selected map manifest for lightweight cache identity.
/// # Errors
/// Returns invalid archive/index/manifest errors or an undeclared map identity.
pub fn inspect_level(path: &Path, id: &str) -> Result<Manifest, String> {
    let file = super::archive::open_file(path)?;
    let reader = PackageReader::new(file).map_err(|e| e.to_string())?;
    inspect_selected(reader, id)
}

fn inspect_selected<R: std::io::Read + std::io::Seek>(
    mut reader: PackageReader<R>,
    id: &str,
) -> Result<Manifest, String> {
    super::project::select(&mut reader, Some(id))?;
    let manifest = read_manifest(&mut reader)?;
    if manifest.id != id {
        return Err(format!(
            "Package manifest does not describe requested level '{id}'"
        ));
    }
    Ok(manifest)
}

pub(crate) fn read_manifest<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
) -> Result<Manifest, String> {
    super::project::select(reader, None)?;
    let bytes = reader.read_entry("manifest.json", crate::engine::package::MAX_MANIFEST_BYTES)?;
    let manifest = Manifest::from_json(&bytes, reader.names())?;
    for entry in &manifest.entries {
        let indexed_bytes = reader.entry_size(&entry.name)?;
        if indexed_bytes != entry.bytes {
            return Err(format!(
                "package entry '{}' declares {} bytes in the manifest but {indexed_bytes} in the archive",
                entry.name, entry.bytes
            ));
        }
    }
    Ok(manifest)
}

/// Canonical content identity shared by package preparation and its cache key.
pub(crate) fn manifest_identity(manifest: &Manifest) -> Result<String, String> {
    Ok(super::hash::sha256_hex(&manifest.to_json()?))
}

/// Content identity of the package a level entry names.
///
/// For an installed package this hashes the canonical manifest record — the
/// package's own statement of what it contains — rather than the file bytes, so
/// the worker can coalesce requests and key its cache without reading every
/// prepared record again.
///
/// # Errors
///
/// Returns an error when the package cannot be opened or its manifest is
/// malformed.
pub fn package_identity(entry: &crate::engine::loader::LevelEntry) -> Result<String, String> {
    match entry.source_type {
        crate::engine::loader::LevelSourceType::Bundled
        | crate::engine::loader::LevelSourceType::Installed => {
            let manifest = inspect_level(&entry.path, &entry.id)?;
            manifest_identity(&manifest)
        }
    }
}

/// Manifest identity paired with the file observed on the reading handle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PackageRevision {
    manifest_sha256: String,
    file: PackageFileIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PackageFileIdentity {
    bytes: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    node: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(windows)]
    file_id: windows_identity::FileId,
}

impl PackageFileIdentity {
    /// A cheap in-flight selection key. The worker still has to admit a
    /// complete manifest and its payloads before any data can be used.
    pub(crate) fn capture(path: &Path) -> Result<Self, String> {
        Self::from_file(&super::archive::open_file(path)?)
    }

    /// Reject stale UI pixels without reading package data on the input
    /// thread. Admission and all play decisions still use opened handles.
    pub(in crate::engine) fn matches_named_metadata(&self, path: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            std::fs::metadata(path).is_ok_and(|metadata| {
                metadata.is_file()
                    && self.bytes == metadata.len()
                    && metadata.modified().ok() == Some(self.modified)
                    && self.node == (metadata.dev(), metadata.ino())
                    && self.changed == (metadata.ctime(), metadata.ctime_nsec())
            })
        }
        #[cfg(windows)]
        {
            self.check_named(path).is_ok()
        }
    }

    pub(crate) fn from_file(file: &File) -> Result<Self, String> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_file() {
            return Err(revision_changed());
        }
        Ok(Self {
            bytes: metadata.len(),
            modified: metadata.modified().map_err(|error| error.to_string())?,
            #[cfg(unix)]
            node: (metadata.dev(), metadata.ino()),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            #[cfg(windows)]
            file_id: windows_identity::FileId::from_file(file)
                .map_err(|error| format!("Cannot verify Windows package file identity: {error}"))?,
        })
    }

    /// A staging writer owns the file while length and timestamps change.
    /// Once writing is complete the full stamp is compared instead.
    pub(crate) fn same_file(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            self.node == other.node
        }
        #[cfg(windows)]
        {
            self.file_id == other.file_id
        }
    }

    pub(crate) fn check_named(&self, path: &Path) -> Result<(), String> {
        let named = super::archive::open_file(path)
            .map_err(|error| format!("{}: {error}", revision_changed()))?;
        if self != &Self::from_file(&named)? {
            return Err(revision_changed());
        }
        Ok(())
    }
}

fn revision_changed() -> String {
    "Map package changed during loading; select the map again".into()
}

pub(super) fn read_package_file<T>(
    path: &Path,
    expected: Option<&PackageFileIdentity>,
    read: impl FnOnce(&mut File) -> Result<T, String>,
) -> Result<(T, PackageFileIdentity), String> {
    let mut file = super::archive::open_file(path)?;
    let before = PackageFileIdentity::from_file(&file)?;
    if expected.is_some_and(|stamp| stamp != &before) {
        return Err(revision_changed());
    }
    let result = read(&mut file)?;
    if before != PackageFileIdentity::from_file(&file)? {
        return Err(revision_changed());
    }
    before.check_named(path)?;
    drop(file);
    Ok((result, before))
}

/// Metadata from one fully checked origin and its declared project view.
/// Other members are individually eligible only after their manifest passes.
pub(crate) struct RelatedMembers {
    pub links: Vec<String>,
    pub verified: std::collections::BTreeSet<String>,
    pub members: std::collections::BTreeSet<String>,
    pub title: String,
}

impl PackageRevision {
    /// Verify the caller's transport identity and admit the selected member
    /// on the same pinned file. The returned guard stays live through Ready.
    pub(crate) fn open_matching(
        path: &Path,
        id: &str,
        matches: impl FnOnce(&mut File) -> Result<bool, String>,
    ) -> Result<Option<(Self, OpenedPackage, File)>, String> {
        let mut guard = super::archive::open_for_checkpoint(path)?;
        let file = PackageFileIdentity::from_file(&guard)?;
        if !matches(&mut guard)? {
            return Ok(None);
        }
        if file != PackageFileIdentity::from_file(&guard)? {
            return Err(revision_changed());
        }
        file.check_named(path)?;
        let (mut reader, project) = super::project::indexed_reader(&mut guard)?;
        let (opened, _) = admit_selected(&mut reader, project, id, None)?;
        drop(reader);
        if file != PackageFileIdentity::from_file(&guard)? {
            return Err(revision_changed());
        }
        file.check_named(path)?;
        let revision = Self {
            manifest_sha256: manifest_identity(&opened.manifest)?,
            file,
        };
        Ok(Some((revision, opened, guard)))
    }

    pub(crate) fn inspect_entry(
        entry: &crate::engine::loader::LevelEntry,
    ) -> Result<(Self, Manifest), String> {
        let (manifest, file) =
            read_package_file(&entry.path, entry.retained_file.as_deref(), |file| {
                inspect_selected(
                    PackageReader::new(file).map_err(|error| error.to_string())?,
                    &entry.id,
                )
            })?;
        Ok((
            Self {
                manifest_sha256: manifest_identity(&manifest)?,
                file,
            },
            manifest,
        ))
    }

    pub(crate) const fn manifest_sha256(&self) -> &str {
        self.manifest_sha256.as_str()
    }

    pub(crate) const fn retained_bytes(&self) -> usize {
        self.manifest_sha256.capacity()
    }

    pub(crate) fn check_named_file(&self, path: &Path) -> Result<(), String> {
        self.file.check_named(path)
    }

    pub(crate) fn matches_file(&self, file: &PackageFileIdentity) -> bool {
        &self.file == file
    }

    pub(crate) fn same_archive(&self, other: &Self) -> bool {
        self.file == other.file
    }

    /// Retains the archive identity while selecting another declared member.
    pub(crate) fn inspect_related(&self, path: &Path, id: &str) -> Result<Self, String> {
        let (manifest, file) = read_package_file(path, Some(&self.file), |file| {
            inspect_selected(
                PackageReader::new(file).map_err(|error| error.to_string())?,
                id,
            )
        })?;
        Ok(Self {
            manifest_sha256: manifest_identity(&manifest)?,
            file,
        })
    }

    /// One opened revision covers the origin, links, regroup allowlist and
    /// display name. Never accept an incomplete view after cancellation or
    /// a named-file replacement, even when individual links were rejected.
    pub(crate) fn related_members(
        &self,
        path: &Path,
        id: &str,
        mut advance: impl FnMut(),
    ) -> Result<RelatedMembers, String> {
        let (related, _) = read_package_file(path, Some(&self.file), |file| {
            let (mut reader, index) = super::project::indexed_reader(file)?;
            let Some(project) = index.as_ref() else {
                let level = open_reader(reader)?.level;
                if level.id != id {
                    return Err(format!("Package does not contain requested level '{id}'"));
                }
                advance();
                advance();
                return Ok(RelatedMembers {
                    links: level.transitions,
                    verified: std::collections::BTreeSet::new(),
                    members: std::collections::BTreeSet::from([level.id]),
                    title: level.name,
                });
            };
            let level = admit_project_member(&mut reader, project, id)?;
            advance();
            let mut links = level.transitions;
            links.sort_unstable();
            links.dedup();
            let mut verified = std::collections::BTreeSet::new();
            for link in &links {
                crate::engine::resources::checkpoint()?;
                let valid = reader.with_project_member(project, link, |member| {
                    read_manifest(member).map(|manifest| manifest.id == *link)
                });
                if valid == Ok(true) {
                    let _inserted = verified.insert(link.clone());
                }
                advance();
            }
            crate::engine::resources::checkpoint()?;
            let title = project
                .map_display_name(id)
                .map_or(level.name, str::to_owned);
            let members = project
                .levels
                .iter()
                .map(|member| member.id.clone())
                .collect();
            advance();
            Ok(RelatedMembers {
                links,
                verified,
                members,
                title,
            })
        })?;
        Ok(related)
    }

    pub(crate) fn open_related_level(
        &self,
        path: &Path,
        id: &str,
    ) -> Result<OpenedPackage, String> {
        read_package_file(path, Some(&self.file), |file| {
            open_selected(
                PackageReader::new(file).map_err(|error| error.to_string())?,
                id,
            )
        })
        .map(|(opened, _)| opened)
    }

    /// Pin the verified archive through the checkpoint's final step. Unix
    /// publishers lock the same opened file before replacing an installation.
    pub(crate) fn hold(&self, path: &Path, id: &str) -> Result<File, String> {
        let mut file = super::archive::open_for_checkpoint(path)?;
        if self.file != PackageFileIdentity::from_file(&file)? {
            return Err(revision_changed());
        }
        let manifest = inspect_selected(
            PackageReader::new(&mut file).map_err(|error| error.to_string())?,
            id,
        )?;
        if self.file != PackageFileIdentity::from_file(&file)?
            || self.manifest_sha256 != manifest_identity(&manifest)?
        {
            return Err(revision_changed());
        }
        self.check_named_file(path)?;
        Ok(file)
    }

    /// Retire stale versions of this file, keeping independent LRU entries
    /// (including other members of the same unchanged project). This is
    /// retention policy only. Lookup still requires exact revision equality.
    pub(crate) fn retain_alongside(&self, selected: &Self) -> bool {
        cfg!(unix) && (!self.file.same_file(&selected.file) || self.file == selected.file)
    }

    pub(crate) fn allows_reuse(&self, other: &Self) -> bool {
        // Cache reuse also requires the Unix change time. Windows still decodes
        // the requested records even when the open file ID matches.
        cfg!(unix) && self == other
    }

    pub(crate) fn open_level(&self, path: &Path, id: &str) -> Result<OpenedPackage, String> {
        self.open_checked(path, id).map(|(opened, _)| opened)
    }

    fn open_checked(&self, path: &Path, id: &str) -> Result<(OpenedPackage, AssetCatalog), String> {
        read_package_file(path, Some(&self.file), |file| {
            let (opened, catalog) = open_selected_with_catalog(
                PackageReader::new(file).map_err(|error| error.to_string())?,
                id,
            )?;
            if manifest_identity(&opened.manifest)? != self.manifest_sha256 {
                return Err(revision_changed());
            }
            Ok((opened, catalog))
        })
        .map(|(inputs, _)| inputs)
    }
}

/// Only an in-progress admission can issue this reader. Independent callers
/// of `load_world` still reselect and verify the manifest before decoding.
pub(crate) struct PlayRecords<'a> {
    reader: PackageReader<&'a mut File>,
    inputs: &'a PlayInputs,
}

impl PlayRecords<'_> {
    pub(crate) fn load(
        mut self,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<WorldRecords, String> {
        let opened = &self.inputs.opened;
        let records = decode_records(
            &mut self.reader,
            assets,
            &opened.manifest,
            Some((&opened.level, &self.inputs.catalog)),
        )?;
        self.inputs.prepare_dynamic_models(assets)?;
        Ok(records)
    }
}

impl PlayInputs {
    pub(crate) fn prepare_dynamic_models(
        &self,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<(), String> {
        let level = &self.opened.level;
        let catalog = self.catalog.assets();
        if !level.elevators.is_empty() {
            assets.prepare_textures(
                crate::engine::elevator::MODEL_IDS
                    .into_iter()
                    .filter_map(|id| catalog.get(id)?.model.as_deref()),
            )?;
        }
        if crate::engine::electrical_panel::present(level) {
            assets.prepare_textures(crate::engine::electrical_panel::MOVING_PARTS.into_iter())?;
        }
        assets.prepare_spawn_templates(level, catalog, |path| {
            self.textures()
                .find_map(|(name, bytes)| (name == path).then_some(bytes))
        })
    }

    /// The before/after and named-file checks enclose admission and the join
    /// of both consumers. No checked view can escape through the return value.
    pub(crate) fn read<T>(
        entry: &crate::engine::loader::LevelEntry,
        assets: &mut crate::engine::props::PropAssets,
        recordings: Option<&mut crate::engine::audio::RecordingPlan>,
        prepare: impl FnOnce(
            &Self,
            PlayRecords<'_>,
            &mut crate::engine::props::PropAssets,
        ) -> Result<T, String>,
    ) -> Result<(Self, crate::engine::entities::PosedActors, T), String> {
        let result = read_package_file(&entry.path, entry.retained_file.as_deref(), |file| {
            let stamp = PackageFileIdentity::from_file(file)?;
            let (mut reader, index) = super::project::indexed_reader(file)?;
            let mut capture = PlayCapture {
                verified: super::dependencies::VerifiedInputs::default(),
                recordings,
            };
            let (opened, checked) =
                admit_selected(&mut reader, index, &entry.id, Some(&mut capture))?;
            let verified = capture.verified;
            let root = crate::engine::assets::resolve_asset_root();
            let catalog = Arc::new(installed_catalog(checked, root.as_deref())?);
            let revision = PackageRevision {
                file: stamp,
                manifest_sha256: manifest_identity(&opened.manifest)?,
            };
            revision.check_named_file(&entry.path)?;
            assets.synchronize_dependencies(&opened.manifest.dependencies);
            assets.use_verified_models(verified.inputs(super::DependencyKind::Model));
            let actors =
                crate::engine::entities::PosedActors::prepare(&opened.level, &catalog, assets)?;
            let inputs = Self {
                revision,
                opened,
                catalog,
                verified,
            };
            let records = PlayRecords {
                reader,
                inputs: &inputs,
            };
            let output = prepare(&inputs, records, assets)?;
            inputs.verified.check()?;
            Ok((inputs, actors, output))
        });
        assets.clear_verified_models();
        result.map(|(prepared, _)| prepared)
    }

    /// A graphics refresh uses retained semantics and pixels. Recheck the
    /// current installed dependencies before trusting cached model handles.
    pub(crate) fn check_retained(
        manifest: &Manifest,
        level: &LevelDef,
        recordings: Option<&mut crate::engine::audio::RecordingPlan>,
    ) -> Result<super::dependencies::VerifiedInputs, String> {
        let root = crate::engine::assets::resolve_asset_root();
        if recordings.is_none() {
            // A retained graphics refresh keeps its installed samples.
            // Verify the exact same dependencies without staging copies.
            let mut verified = super::dependencies::VerifiedInputs::metadata_only();
            check_dependencies(manifest, root.as_deref(), Some(&mut verified))?;
            return Ok(verified);
        }
        let mut capture = PlayCapture {
            verified: super::dependencies::VerifiedInputs::default(),
            recordings,
        };
        capture.dependencies(manifest, root.as_deref(), level)?;
        Ok(capture.verified.release_bytes())
    }

    pub(crate) const fn revision(&self) -> &PackageRevision {
        &self.revision
    }
    pub(crate) const fn opened(&self) -> &OpenedPackage {
        &self.opened
    }
    pub(in crate::engine) const fn catalog(&self) -> &Arc<PropCatalog> {
        &self.catalog
    }
    pub(in crate::engine) fn textures(&self) -> impl Iterator<Item = (&str, Arc<[u8]>)> {
        self.verified.inputs(super::DependencyKind::Texture)
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        PackageRevision,
        OpenedPackage,
        super::dependencies::VerifiedInputs,
    ) {
        (self.revision, self.opened, self.verified.release_bytes())
    }
}

/// Reads a world independently of the original semantic admission.
///
/// # Errors
/// Rejects a changed archive, invalid records or stale dependencies.
pub fn load_world(
    path: &Path,
    manifest: &Manifest,
    assets: &mut crate::engine::props::PropAssets,
) -> Result<LoadedWorld, String> {
    let file = super::archive::open_file(path)?;
    let mut reader = PackageReader::new(file).map_err(|error| error.to_string())?;
    decode_world(&mut reader, manifest, assets, None)
}

/// Reads a world from an in-memory package.
///
/// # Errors
///
/// Returns the same errors as [`load_world`].
pub fn load_world_bytes(
    bytes: &[u8],
    manifest: &Manifest,
    assets: &mut crate::engine::props::PropAssets,
) -> Result<LoadedWorld, String> {
    let mut reader = package_reader(bytes)?;
    decode_world(&mut reader, manifest, assets, None)
}

fn decode_world<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    manifest: &Manifest,
    assets: &mut crate::engine::props::PropAssets,
    inputs: Option<(&LevelDef, &PropCatalog)>,
) -> Result<LoadedWorld, String> {
    // Semantics and geometry can be read in separate operations. The archive
    // opened for this operation must still be the one those semantics name;
    // check before dependency synchronization can mutate the asset cache.
    super::project::select(reader, Some(&manifest.id))?;
    let current_manifest = read_manifest(reader)?;
    if manifest_identity(&current_manifest)? != manifest_identity(manifest)? {
        return Err(format!(
            "package '{}' changed while loading; reload the level",
            manifest.id
        ));
    }
    // Manifest-only callers have no borrowed snapshot. Admit their semantic
    // inputs once when an installed asset tree is available.
    let standalone = if inputs.is_none() && assets.root().is_some() {
        let level = read_semantic_level(reader, manifest)?;
        validate_semantics(reader, manifest, &level)?;
        let catalog = check_catalog_build_input(reader, manifest, &level, assets.root())?;
        Some((level, installed_catalog(catalog, assets.root())?))
    } else {
        None
    };
    let semantics = inputs.or_else(|| standalone.as_ref().map(|(level, catalog)| (level, catalog)));
    assets.synchronize_dependencies(&manifest.dependencies);
    let records = decode_records(reader, assets, manifest, semantics)?;
    Ok(LoadedWorld {
        mesh: records.mesh,
        props: records.props,
        collision: records.collision,
        navigation: records.navigation.into_grid(),
    })
}

/// Reattaches texture allocations for compiled material variants. Only semantic
/// catalog references are resolved here. The geometry stays prepared.
fn material_variant_textures(
    semantics: Option<(&LevelDef, &PropCatalog)>,
    assets: &mut crate::engine::props::PropAssets,
    batches: &[PropMeshBatch],
) -> Result<std::collections::HashMap<String, Vec<Arc<crate::engine::loader::RawImage>>>, String> {
    let required: std::collections::HashSet<&str> = batches
        .iter()
        .filter(|batch| batch.model.contains("#materials-"))
        .map(|batch| batch.model.as_str())
        .collect();
    let mut textures = std::collections::HashMap::new();
    if required.is_empty() {
        return Ok(textures);
    }
    let root = assets
        .root()
        .ok_or("prop material variants require the installed asset bundle")?;
    let (level, catalog) =
        semantics.ok_or("prop material variants require the installed catalog")?;
    let mut overrides = std::collections::BTreeMap::new();
    for prop in level
        .props
        .iter()
        .filter(|prop| !prop.material_overrides.is_empty())
    {
        crate::engine::resources::checkpoint()?;
        let Some(path) = catalog.get(&prop.model).model else {
            continue;
        };
        let identity =
            crate::engine::props::model_variant_identity(&path, &prop.material_overrides);
        if required.contains(identity.as_str()) {
            let _previous = overrides.insert(identity, (path, &prop.material_overrides));
        }
    }
    if overrides.is_empty() {
        return Err("material variant references are empty".into());
    }
    let materials = crate::engine::materials::resolve_prop_materials(
        overrides
            .values()
            .flat_map(|(_, slots)| slots.values().map(String::as_str)),
        catalog.assets(),
        root,
    )?;
    for (identity, (path, slots)) in overrides {
        let source = assets.resolve(&path)?;
        let images = crate::engine::render::override_prop_textures(&source, slots, &materials)?;
        let _previous = textures.insert(identity, images);
    }
    Ok(textures)
}

fn attach_prop_textures(
    props: &mut [PropMeshBatch],
    assets: &mut crate::engine::props::PropAssets,
    variant_textures: &std::collections::HashMap<String, Vec<Arc<crate::engine::loader::RawImage>>>,
) {
    for batch in props {
        if let Some(textures) = variant_textures.get(&batch.model) {
            batch.textures.clone_from(textures);
            continue;
        }
        match assets.resolve(&batch.model) {
            Ok(asset) => {
                batch.textures.clone_from(&asset.model.textures);
            }
            Err(error) => {
                // A missing model degrades to the diagnostic sheet, exactly
                // like a missing surface texture: the world still boots (the
                // empty-install recovery path has no asset tree at all), and
                // the failure is reported once per model.
                crate::engine::logging::warn_once(
                    format!("package-model:{}", batch.model),
                    format!(
                        "[props] compiled prop model '{}' is unavailable ({error}); \
                         drawing the diagnostic sheet",
                        batch.model
                    ),
                );
                let slots = batch
                    .submeshes
                    .iter()
                    .filter_map(|submesh| submesh.texture)
                    .max()
                    .map_or(1_usize, |slot| usize::from(slot).saturating_add(1));
                let diagnostic = Arc::new(crate::engine::materials::missing_texture());
                batch.textures = std::iter::repeat_n(diagnostic, slots).collect();
            }
        }
    }
}

fn trace_prop_parse(props: &[PropMeshBatch], encoded_bytes: usize) {
    if std::env::var("PLACES_BENCH_RESOURCE_TRACE").as_deref() == Ok("1") {
        crate::engine::logging::info(format!(
            "[memory-stage] props-parsed encoded_record_bytes={} retained_vertex_bytes={} private_bytes={:?}",
            encoded_bytes,
            props.iter().fold(0_usize, |bytes, batch| bytes
                .saturating_add(batch.vertices.retained_bytes())),
            crate::engine::resources::process_memory_bytes()
        ));
    }
}

fn decode_records<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    assets: &mut crate::engine::props::PropAssets,
    manifest: &Manifest,
    semantics: Option<(&LevelDef, &PropCatalog)>,
) -> Result<WorldRecords, String> {
    let mut records = prepared::Reader::new(reader, manifest, "world")?;
    let mesh = records.mesh()?;
    let mut props = records.props()?;
    let variant_textures = material_variant_textures(semantics, assets, &props)?;
    assets.prepare_textures(
        props
            .iter()
            .filter(|batch| !variant_textures.contains_key(&batch.model))
            .map(|batch| batch.model.as_str()),
    )?;
    attach_prop_textures(&mut props, assets, &variant_textures);
    records.timer.step("prop-textures");
    let placement = if let Some((level, catalog)) = semantics {
        let mounts = crate::engine::lighting::FixturePlacement::new(level);
        crate::engine::render::share_canonical_props(&mut props, level, catalog, assets, &mounts)?;
        Some(mounts)
    } else {
        None
    };
    records.timer.step("prop-canonical-sharing");
    let collision = records.collision(semantics.map(|(level, _)| level))?;
    let navigation = records.navigation()?;
    records.timer.step("collision-nav");
    crate::engine::progress::check_cancelled()?;
    Ok(WorldRecords {
        mesh,
        props,
        collision,
        navigation,
        placement,
    })
}

fn read_named_entry<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    manifest: &Manifest,
    name: &str,
    limit: u64,
) -> Result<Vec<u8>, String> {
    let entry = manifest
        .entry(name)
        .ok_or_else(|| format!("manifest does not declare '{name}'"))?;
    reader.read_verified(name, limit, Some(&entry.sha256))
}

fn requires_compound_door_actions(level: &LevelDef) -> bool {
    level
        .props
        .iter()
        .filter_map(|prop| prop.animated_door.as_ref())
        .any(|door| door.locked || door.boxes.iter().any(|shape| !shape.grounding))
}

fn validate_required_capabilities(level: &LevelDef, manifest: &Manifest) -> Result<(), String> {
    if level.wall_segments.is_empty() != manifest.world.oriented_collision.is_none() {
        return Err(
            "Directed wall runs and the oriented collision record must occur together".into(),
        );
    }
    for capability in required_level_capabilities(level) {
        if !manifest
            .required_capabilities
            .iter()
            .any(|entry| entry == capability)
        {
            return Err(format!("Map requires {capability}"));
        }
    }
    Ok(())
}

pub(crate) fn audio_capabilities(level: &LevelDef) -> impl Iterator<Item = &'static str> {
    [
        (
            !level.acoustic_materials.is_empty()
                || level.rooms.iter().any(|room| {
                    room.acoustics != crate::engine::audio::acoustics::RoomAcoustics::default()
                }),
            "material-acoustics-v1",
        ),
        (
            !crate::engine::audio::LevelAudio::from(level).is_empty(),
            "level-audio-v1",
        ),
    ]
    .into_iter()
    .filter_map(|(required, capability)| required.then_some(capability))
}

pub(crate) fn mode_capabilities(level: &LevelDef) -> impl Iterator<Item = &'static str> {
    use crate::engine::{game_mode, level::zombie_horde};
    [
        (level.game_mode.is_some(), "game-modes-v1"),
        (
            game_mode::prop_hunt_enabled(level),
            game_mode::PROP_HUNT_CAPABILITY,
        ),
        (
            zombie_horde::enabled(level),
            zombie_horde::RUNTIME_CAPABILITY,
        ),
        (
            zombie_horde::requires_economy(level),
            zombie_horde::ECONOMY_CAPABILITY,
        ),
        (
            zombie_horde::requires_progression(level),
            zombie_horde::PROGRESSION_CAPABILITY,
        ),
    ]
    .into_iter()
    .filter_map(|(required, capability)| required.then_some(capability))
}

fn required_level_capabilities(level: &LevelDef) -> impl Iterator<Item = &'static str> {
    use crate::engine::entities::logic;
    [
        (
            !level.wall_segments.is_empty(),
            super::manifest::ORIENTED_WALLS,
        ),
        (
            crate::engine::electrical_panel::present(level),
            crate::engine::electrical_panel::CAPABILITY,
        ),
        (level.tools.crowbar, "player-tools-v1"),
        (logic::required(level), logic::CAPABILITY),
        (
            crate::engine::entities::npc_pistol::required(level),
            crate::engine::rules::pistol::CAPABILITY,
        ),
        (
            level.requires_entity_health_rules(),
            "entity-health-rules-v1",
        ),
        (
            level
                .encounter
                .as_ref()
                .is_some_and(|e| e.companion_count > 1),
            "encounter-groups-v1",
        ),
        (
            level.encounter.is_some() || level.spawn_points.iter().any(|p| p.zone.is_some()),
            "encounter-v1",
        ),
        (
            level.stairs.iter().any(|stair| stair.reverse),
            "reverse-stairs-v1",
        ),
        (level.uses_actor_lifecycle(), "actor-lifecycle-v1"),
        (
            requires_compound_door_actions(level),
            "animated-door-actions-v1",
        ),
        (
            level
                .sequences
                .iter()
                .any(|sequence| sequence.cinematic.is_some()),
            "live-cinematics-v1",
        ),
        (
            level.props.iter().any(|prop| {
                prop.tall_guest
                    .as_ref()
                    .is_some_and(|guest| !guest.prey_targets.is_empty())
                    || prop
                        .feltling
                        .as_ref()
                        .is_some_and(|prey| prey.mode == crate::engine::feltling::Mode::Flee)
            }),
            "whole-prey-v1",
        ),
        (
            level.props.iter().any(|prop| prop.tall_guest.is_some()),
            "tall-guest-v1",
        ),
        (
            level.props.iter().any(|prop| prop.feltling.is_some()),
            "feltling-v1",
        ),
        (!level.elevators.is_empty(), "elevators-v1"),
        (
            level
                .global_illuminators
                .iter()
                .any(|light| light.visual.is_some()),
            "celestial-visuals-v1",
        ),
        (
            crate::engine::ai::authoring::level_requires_shared_ai(level),
            "shared-ai-v1",
        ),
        (level.has_character_textures(), "character-textures-v1"),
        (level.has_mannequin_pins(), "miniature-pins-v1"),
    ]
    .into_iter()
    .filter_map(|(required, capability)| required.then_some(capability))
    .chain(mode_capabilities(level))
    .chain(audio_capabilities(level))
}
