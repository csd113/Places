//! Player-side compiled package loading.
//!
//! The player opens a package, reads its manifest and validated semantics once
//! for discovery and material resolution. Every preset installs the same
//! geometry, collision and navigation. Lighting is evaluated by the renderer.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;

use crate::engine::assets::AssetCatalog;
use crate::engine::level::LevelDef;
use crate::engine::loader::PropCatalog;
use crate::engine::package::collision::CompiledCollision;
use crate::engine::package::{MAX_SEMANTICS_BYTES, Manifest, PackageReader};
use crate::engine::render::{LevelMesh, PropMeshBatch};

pub(crate) mod prepared;

#[cfg(windows)]
pub(super) mod windows_identity;

#[derive(Deserialize)]
struct CatalogBuildInput {
    revision: u32,
    catalog_sha256: String,
    #[serde(default)]
    catalog_inputs: Option<super::catalog_inputs::CatalogInputs>,
}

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
/// Both CPU workers borrow this pair while the archive is checked on reopen.
pub(crate) struct PlayInputs<'a> {
    revision: &'a PackageRevision,
    opened: OpenedPackage,
    catalog: Arc<PropCatalog>,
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
    let mut reader = PackageReader::new(file).map_err(|error| error.to_string())?;
    let project = super::project::read_index(&mut reader)?;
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
pub(crate) fn discovery_identity(path: &Path) -> Result<String, String> {
    let mut reader =
        PackageReader::new(super::archive::open_file(path)?).map_err(|error| error.to_string())?;
    let project = super::project::read_index(&mut reader)?;
    if let Some(index) = &project {
        let _member = super::project::select_index(&mut reader, index, None)?;
    }
    metadata_identity(&read_manifest(&mut reader)?, project.as_ref())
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
) -> Result<(OpenedPackage, Option<AssetCatalog>), String> {
    let project = super::project::read_index(&mut reader)?;
    if let Some(index) = &project {
        let _member = super::project::select_index(&mut reader, index, Some(id))?;
    }
    let project_map_name = project
        .as_ref()
        .and_then(|index| index.map_display_name(id))
        .map(str::to_owned);
    let project_id = project.map(|index| index.project.id);
    let root = crate::engine::assets::resolve_asset_root();
    let (mut opened, catalog) = open_reader_with_asset_root(&mut reader, root.as_deref())?;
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
) -> Result<(OpenedPackage, Option<AssetCatalog>), String> {
    // CLI import and menu discovery need the same admission as worker loads.
    let _scope = crate::engine::resources::admission_scope();
    let manifest = read_manifest(reader)?;
    let level = read_semantic_level(reader, &manifest)?;
    validate_semantics(reader, &manifest, &level)?;
    let catalog = check_catalog_build_input(reader, &manifest, &level, root)?;
    check_dependencies(&manifest, root)?;
    if let Some(assets) = root {
        crate::engine::audio::LevelAudio::from(&level).validate(assets)?;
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
    if level
        .transitions
        .iter()
        .any(|id| !permits_project_level(id))
    {
        return Err("Level transitions require the complete project package and project-transitions-v1 capability; use Export project or Build+Play".into());
    }
    validate_member_semantics(manifest, level)
}

fn validate_stored_receivers(level: &LevelDef) -> Result<(), String> {
    // One producer prepared the entire member. Try the effective angles
    // first. Only a member that passes as a whole at the historical angles
    // can use that compatibility path. Neither check mutates the record.
    let surfaces = crate::engine::level::LevelSurfaces::new(level);
    let gridded = level
        .decals
        .iter()
        .enumerate()
        .filter(|(_, decal)| decal.follows_ceiling_grid());
    if let Err(error) = gridded
        .clone()
        .try_for_each(|(index, decal)| surfaces.check_decal_receiver(index, decal))
    {
        for (index, decal) in gridded {
            let mut legacy = decal.clone();
            legacy.align = crate::engine::level::DecalAlign::None;
            if surfaces.check_decal_receiver(index, &legacy).is_err() {
                return Err(error);
            }
        }
    }
    Ok(())
}

/// Compiler reuse also checks a detached member before its siblings are
/// assembled. Only the enclosing project can admit transition destinations.
pub(crate) fn validate_member_semantics(
    manifest: &Manifest,
    level: &LevelDef,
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
    crate::engine::loader::validate_level(level)?;
    super::dependencies::validate_audio(level, &manifest.dependencies)?;
    validate_stored_receivers(level)?;
    zombie_horde::validate_playable(level)?;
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

/// Optional compiler provenance pins new packages to their prepared catalog.
/// Older packages without this record retain their existing format contract.
fn check_catalog_build_input<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    manifest: &Manifest,
    level: &LevelDef,
    root: Option<&Path>,
) -> Result<Option<AssetCatalog>, String> {
    const NAME: &str = "build-inputs.json";
    let Some(entry) = manifest.entry(NAME) else {
        return Ok(None);
    };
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
    // Source, tool and capture fields govern developer rebuilds; runtime only
    // consumes the catalog identity from this declared revision.
    let inputs: CatalogBuildInput = serde_json::from_slice(&bytes)
        .map_err(|error| format!("package '{NAME}' is malformed: {error}"))?;
    if !matches!(inputs.revision, 1 | 2) {
        return Err(format!(
            "package '{NAME}' revision {} is unsupported; rebuild with places-map-compiler",
            inputs.revision
        ));
    }
    if inputs.catalog_sha256.len() != 64
        || !inputs
            .catalog_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format!("package '{NAME}' has an invalid catalog SHA-256"));
    }
    let Some(installed_root) = root else {
        return Err("Package requires installed catalog.json for provenance verification; install the complete payload or set PLACES_ASSET_ROOT".into());
    };
    let catalog_bytes = crate::engine::project::read_bounded_file(
        &installed_root.join("catalog.json"),
        u64::try_from(crate::engine::assets::MAX_CATALOG_JSON_BYTES)
            .map_err(|error| error.to_string())?,
    )?;
    if inputs.revision == 2 {
        let expected = inputs
            .catalog_inputs
            .ok_or("Package catalog closure is absent; rebuild package")?;
        let _identity = expected.identity()?;
        let catalog = expected.verified_catalog(level, &catalog_bytes, &inputs.catalog_sha256)?
            .ok_or("Package referenced catalog definitions changed; rebuild this level with places-map-compiler")?;
        return Ok(Some(catalog));
    }
    let actual = super::hash::sha256_hex(&catalog_bytes);
    if actual != inputs.catalog_sha256 {
        return Err(format!(
            "package catalog.json SHA-256 changed (recorded {}, installed {actual}); \
             rebuild this package against the installed catalog with places-map-compiler",
            inputs.catalog_sha256
        ));
    }
    let text = std::str::from_utf8(&catalog_bytes).map_err(|error| error.to_string())?;
    AssetCatalog::from_json_str(text).map(Some)
}

fn installed_catalog(catalog: Option<AssetCatalog>, asset_root: Option<&Path>) -> PropCatalog {
    match (catalog, asset_root) {
        (Some(checked), Some(root)) => {
            PropCatalog::from_installed_catalog(&root.join("catalog.json"), checked)
                .unwrap_or_default()
        }
        (None, Some(root)) => {
            PropCatalog::load_from_path(&root.join("catalog.json")).unwrap_or_default()
        }
        _ => PropCatalog::builtin(),
    }
}

/// Enforces the declared dependency identities before a package is used.
///
/// With an installed asset bundle, a declared model or texture must exist with
/// exactly the recorded size and SHA-256. The digest streams once during this
/// package-open pass; frame rendering never rehashes assets. A substituted or
/// resized resource is a load error naming the dependency. Required external
/// dependencies cannot be bypassed by running without an asset root.
fn check_dependencies(manifest: &Manifest, root: Option<&Path>) -> Result<(), String> {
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
        super::dependencies::validate(installed_root, dependency)?;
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
    fn from_file(file: &File) -> Result<Self, String> {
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

    fn check_named(&self, path: &Path) -> Result<(), String> {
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

fn read_package_file<T>(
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

impl PackageRevision {
    pub(crate) fn inspect(path: &Path, id: &str) -> Result<(Self, Manifest), String> {
        Self::inspect_file(path, id, None)
    }

    pub(crate) fn inspect_entry(
        entry: &crate::engine::loader::LevelEntry,
    ) -> Result<(Self, Manifest), String> {
        Self::inspect_file(&entry.path, &entry.id, entry.retained_file.as_deref())
    }

    fn inspect_file(
        path: &Path,
        id: &str,
        expected: Option<&PackageFileIdentity>,
    ) -> Result<(Self, Manifest), String> {
        let (manifest, file) = read_package_file(path, expected, |file| {
            inspect_selected(
                PackageReader::new(file).map_err(|error| error.to_string())?,
                id,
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

    /// Reads the authored name from the same verified archive as this revision.
    pub(crate) fn related_title(&self, path: &Path, id: &str) -> Result<String, String> {
        read_package_file(path, Some(&self.file), |file| {
            let mut reader = PackageReader::new(file).map_err(|error| error.to_string())?;
            if let Some(index) = super::project::read_index(&mut reader)? {
                let _member = super::project::select_index(&mut reader, &index, Some(id))?;
                if let Some(title) = index.map_display_name(id) {
                    return Ok(title.to_owned());
                }
            }
            let manifest = read_manifest(&mut reader)?;
            let level = read_semantic_level(&mut reader, &manifest)?;
            if manifest.id != id || level.id != id {
                return Err(format!("Package does not contain requested level '{id}'"));
            }
            Ok(level.name)
        })
        .map(|(title, _)| title)
    }

    pub(crate) fn linked_members(&self, path: &Path, id: &str) -> Result<Vec<String>, String> {
        Ok(self.open_related_level(path, id)?.level.transitions)
    }

    /// Every member id declared by this exact verified archive. A project
    /// grants arbitrary regroup destinations only to declared members.
    pub(crate) fn member_ids(&self, path: &Path) -> Result<Vec<String>, String> {
        read_package_file(path, Some(&self.file), |file| {
            let mut reader = PackageReader::new(file).map_err(|error| error.to_string())?;
            if let Some(index) = super::project::read_index(&mut reader)? {
                return Ok(index.levels.into_iter().map(|level| level.id).collect());
            }
            Ok(vec![read_manifest(&mut reader)?.id])
        })
        .map(|(ids, _)| ids)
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

    pub(crate) fn allows_reuse(&self, other: &Self) -> bool {
        // Cache reuse also requires the Unix change time. Windows still decodes
        // the requested records even when the open file ID matches.
        cfg!(unix) && self == other
    }

    pub(crate) fn open_level(&self, path: &Path, id: &str) -> Result<OpenedPackage, String> {
        self.open_checked(path, id).map(|(opened, _)| opened)
    }

    fn open_checked(
        &self,
        path: &Path,
        id: &str,
    ) -> Result<(OpenedPackage, Option<AssetCatalog>), String> {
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

    pub(crate) fn open_for_play(&self, path: &Path, id: &str) -> Result<PlayInputs<'_>, String> {
        let (opened, checked) = self.open_checked(path, id)?;
        let root = crate::engine::assets::resolve_asset_root();
        let catalog = installed_catalog(checked, root.as_deref());
        Ok(PlayInputs {
            revision: self,
            opened,
            catalog: Arc::new(catalog),
        })
    }
}

impl PlayInputs<'_> {
    pub(crate) const fn opened(&self) -> &OpenedPackage {
        &self.opened
    }

    pub(in crate::engine) const fn catalog(&self) -> &Arc<PropCatalog> {
        &self.catalog
    }

    pub(crate) fn into_opened(self) -> OpenedPackage {
        self.opened
    }

    pub(crate) fn load_world(
        &self,
        path: &Path,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<LoadedWorld, String> {
        read_package_file(path, Some(&self.revision.file), |file| {
            let mut reader = PackageReader::new(file).map_err(|error| error.to_string())?;
            decode_world(
                &mut reader,
                &self.opened.manifest,
                assets,
                Some((&self.opened.level, &self.catalog)),
            )
        })
        .map(|(world, _)| world)
    }
}

/// Reads the world and attaches its prop textures from the catalog.
///
/// # Errors
/// Returns an error if the package changed or a prepared record is invalid.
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
        Some((level, installed_catalog(catalog, assets.root())))
    } else {
        None
    };
    let semantics = inputs.or_else(|| standalone.as_ref().map(|(level, catalog)| (level, catalog)));
    assets.synchronize_dependencies(&manifest.dependencies);
    decode_records(reader, assets, manifest, semantics)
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
) -> Result<LoadedWorld, String> {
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
    if let Some((level, catalog)) = semantics {
        let mounts = crate::engine::lighting::FixturePlacement::new(level);
        crate::engine::render::share_canonical_props(&mut props, level, catalog, assets, &mounts)?;
    }
    records.timer.step("prop-canonical-sharing");
    let collision = records.collision()?;
    let navigation = records.navigation()?;
    records.timer.step("collision-nav");
    crate::engine::progress::check_cancelled()?;
    Ok(LoadedWorld {
        mesh,
        props,
        collision,
        navigation,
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
    let bytes = reader.read_entry(name, limit)?;
    let actual = crate::engine::package::hash::sha256_hex(&bytes);
    if actual != entry.sha256 {
        return Err(format!(
            "package entry '{name}' has hash {actual}, manifest says {}",
            entry.sha256
        ));
    }
    Ok(bytes)
}

fn requires_compound_door_actions(level: &LevelDef) -> bool {
    level
        .props
        .iter()
        .filter_map(|prop| prop.animated_door.as_ref())
        .any(|door| door.locked || door.boxes.iter().any(|shape| !shape.grounding))
}

fn validate_required_capabilities(level: &LevelDef, manifest: &Manifest) -> Result<(), String> {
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

fn required_level_capabilities(level: &LevelDef) -> impl Iterator<Item = &'static str> {
    use crate::engine::{entities::logic, level::zombie_horde};
    [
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
        (level.game_mode.is_some(), "game-modes-v1"),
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
    .chain(audio_capabilities(level))
}
