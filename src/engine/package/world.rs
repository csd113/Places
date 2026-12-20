//! Player-side compiled package loading.
//!
//! The player opens a package, reads its manifest and validated semantics once
//! for discovery and material resolution, then reads exactly one quality
//! variant's prepared records for installation. Nothing here emits geometry,
//! bakes light, plans charts or captures reflections: the records are the
//! compiler's finished products, decoded under the package's own bounds.
//!
//! Reflection captures are required for a variant that renders reflections:
//! the player uploads the compiler's cubemaps instead of rendering its own.
//! A package built without the GPU capture step is refused with an actionable
//! error rather than silently rendering without reflections.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::engine::level::LevelDef;
use crate::engine::lighting::LevelLighting;
use crate::engine::lighting::lightmap::LevelLightmaps;
use crate::engine::materials::MaterialTable;
use crate::engine::package::collision::{CompiledCollision, read_collision};
use crate::engine::package::ktx2::{self, Ktx2Rgba16f};
use crate::engine::package::lighting::read_lighting;
use crate::engine::package::lightmaps::read_lightmaps_owned;
use crate::engine::package::manifest::{Manifest, ProbePayload, Variant};
use crate::engine::package::mesh::read_mesh;
use crate::engine::package::props::read_props_compact as read_props;
use crate::engine::package::{
    MAX_BINARY_BYTES, MAX_COLLISION_BYTES, MAX_ENTRY_BYTES, MAX_LIGHTING_BYTES,
    MAX_LIGHTMAP_ATLAS_BYTES, MAX_LIGHTMAP_METADATA_BYTES, MAX_MATERIALS_BYTES,
    MAX_NAVIGATION_BYTES, MAX_SEMANTICS_BYTES, PackageReader,
};
use crate::engine::quality::LightmapQuality;
use crate::engine::render::{LevelMesh, PropMeshBatch};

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

/// One prepared quality variant, decoded and ready for installation.
pub struct LoadedVariant {
    pub static_light_off: Option<Arc<crate::engine::render::StaticLightState>>,
    /// The lightmap quality this variant answers.
    pub lightmap_quality: LightmapQuality,
    /// Prepared static geometry.
    pub mesh: LevelMesh,
    /// Prepared static prop batches, with textures attached from the catalog
    /// models the manifest identifies.
    pub props: Vec<PropMeshBatch>,
    /// The compiler's baked lighting.
    pub lighting: LevelLighting,
    /// Prepared lightmap atlas, absent for the vertex-lit variant or a
    /// recorded fill fallback.
    pub lightmaps: Option<Arc<LevelLightmaps>>,
    /// The prepared irradiance field for moving objects, when the variant has
    /// one.
    pub irradiance: Option<Arc<crate::engine::lighting::probes::ProbeField>>,
    /// Compiled static collision.
    pub collision: CompiledCollision,
    /// The baked navigation grid this variant was compiled with.
    pub navigation: crate::engine::package::navigation::NavGrid,
    /// Prepared reflection probe captures, keyed by face size.
    pub probes: ProbeCaptures,
}

/// Reflection probe captures for both runtime face sizes.
#[derive(Clone, Debug, Default)]
pub struct ProbeCaptures {
    /// 48-texel captures (Reflections Medium).
    pub medium: Option<Arc<ProbeCapture>>,
    /// 64-texel captures (Reflections Full).
    pub full: Option<Arc<ProbeCapture>>,
}

impl ProbeCaptures {
    /// True when both runtime face sizes are present.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.medium.is_some() && self.full.is_some()
    }

    /// The capture for one face size.
    #[must_use]
    pub fn for_face_size(&self, face_edge: u32) -> Option<&ProbeCapture> {
        match face_edge {
            crate::engine::render::PROBE_FACE_SIZE_MEDIUM => self.medium.as_deref(),
            crate::engine::render::PROBE_FACE_SIZE_FULL => self.full.as_deref(),
            _ => None,
        }
    }
}

/// One face-size set of probe captures.
#[derive(Clone, Debug)]
pub struct ProbeCapture {
    /// Base face edge in texels.
    pub face_edge: u32,
    /// Mip levels every probe chain carries, base level first.
    pub levels: u32,
    /// Probe positions, in routing order.
    pub points: Vec<[f32; 3]>,
    /// One mip chain per probe, in routing order: level 0 first, six RGBA8
    /// faces per level, each level's faces sized `(face_edge >> level)`.
    pub chains: Vec<Vec<[Vec<u8>; 6]>>,
}

/// Positions record of one probe payload.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProbePositions {
    /// Record version.
    pub record_version: u16,
    /// Face edge this payload was captured at.
    pub face_edge: u32,
    /// Mip levels every probe chain in this payload carries.
    pub levels: u32,
    /// Probe positions in routing order.
    pub points: Vec<[f32; 3]>,
}

/// Current pre-release probe positions version; superseded layouts require recompilation.
pub const PROBE_POSITIONS_VERSION: u16 = 1;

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
    mut reader: PackageReader<R>,
    id: &str,
) -> Result<OpenedPackage, String> {
    let project = super::project::read_index(&mut reader)?;
    if let Some(index) = &project {
        let _member = super::project::select_index(&mut reader, index, Some(id))?;
    }
    let project_map_name = project
        .as_ref()
        .and_then(|index| index.map_display_name(id))
        .map(str::to_owned);
    let project_id = project.map(|index| index.project.id);
    let mut opened = open_reader(reader)?;
    opened.project_id = project_id;
    opened.project_map_name = project_map_name;
    if opened.level.id != id {
        return Err(format!("Package does not contain requested level '{id}'"));
    }
    Ok(opened)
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
            manifest.entry_read_limit(entry),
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
    open_reader_with_asset_root(&mut reader, root.as_deref())
}

pub(super) fn admit_project_member<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    index: &super::project::ProjectPackage,
    id: &str,
) -> Result<LevelDef, String> {
    let root = crate::engine::assets::resolve_asset_root();
    let opened = reader.with_project_member(index, id, |member| {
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
) -> Result<OpenedPackage, String> {
    // CLI import and menu discovery need the same admission as worker loads.
    let _scope = crate::engine::resources::admission_scope();
    let manifest = read_manifest(reader)?;
    let level = read_semantic_level(reader, &manifest)?;
    validate_semantics(reader, &manifest, &level)?;
    check_catalog_build_input(reader, &manifest, &level, root)?;
    check_dependencies(&manifest, root)?;
    Ok(OpenedPackage {
        project_id: None,
        project_map_name: None,
        manifest,
        level,
    })
}

/// Reads the bounded, typed semantics used for native package admission.
pub(crate) fn read_semantic_level<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    manifest: &Manifest,
) -> Result<LevelDef, String> {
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
    for destination in &level.transitions {
        if !permits_project_level(destination)
            || !manifest
                .required_capabilities
                .iter()
                .any(|capability| capability == "project-transitions-v1")
        {
            return Err("Level transitions require the complete project package and project-transitions-v1 capability; use Export project or Build+Play".into());
        }
    }
    crate::engine::loader::validate_level(level)?;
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
    validate_lighting_requirement(level, manifest)?;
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

/// Required presentation policy is semantic; never accept a package whose
/// prepared variants cannot satisfy it, or let older hosts ignore the policy.
pub(crate) fn validate_lighting_requirement(
    level: &LevelDef,
    manifest: &Manifest,
) -> Result<(), String> {
    if level.requires_full_lighting
        && (!manifest.variants.iter().any(|variant| {
            variant.lightmap_quality == "full"
                && variant.entries.lightmaps.is_some()
                && variant.entries.lightmaps_meta.is_some()
                && variant.lightmap_failure.is_none()
        }) || !manifest
            .required_capabilities
            .iter()
            .any(|capability| capability == "full-lighting-v1"))
    {
        return Err("This map requires a prepared Full lighting atlas and full-lighting-v1 capability; rebuild its package with Full lighting (vertex fallback is unavailable for this map)".into());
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
) -> Result<(), String> {
    const NAME: &str = "build-inputs.json";
    let Some(entry) = manifest.entry(NAME) else {
        return Ok(());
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
    if inputs.revision == 2 {
        let expected = inputs
            .catalog_inputs
            .ok_or("Package catalog closure is absent; rebuild package")?;
        let _identity = expected.identity()?;
        let catalog_bytes = crate::engine::project::read_bounded_file(
            &installed_root.join("catalog.json"),
            8 * 1024 * 1024,
        )?;
        if !expected.matches_installed(level, &catalog_bytes, &inputs.catalog_sha256)? {
            return Err("Package referenced catalog definitions changed; rebuild this level with places-map-compiler".into());
        }
        return Ok(());
    }
    let actual = crate::engine::package::hash::sha256_file(&installed_root.join("catalog.json"))
        .map_err(|error| format!("package catalog.json could not be verified: {error}"))?;
    if actual != inputs.catalog_sha256 {
        return Err(format!(
            "package catalog.json SHA-256 changed (recorded {}, installed {actual}); \
             rebuild this package against the installed catalog with places-map-compiler",
            inputs.catalog_sha256
        ));
    }
    Ok(())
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
        read_package_file(path, Some(&self.file), |file| {
            let opened = open_selected(
                PackageReader::new(file).map_err(|error| error.to_string())?,
                id,
            )?;
            if manifest_identity(&opened.manifest)? != self.manifest_sha256 {
                return Err(revision_changed());
            }
            Ok(opened)
        })
        .map(|(opened, _)| opened)
    }

    pub(crate) fn load_variant(
        &self,
        path: &Path,
        manifest: &Manifest,
        quality: LightmapQuality,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<LoadedVariant, String> {
        read_package_file(path, Some(&self.file), |file| {
            let mut reader = PackageReader::new(file).map_err(|error| error.to_string())?;
            decode_named_variant(&mut reader, manifest, quality, assets)
        })
        .map(|(variant, _)| variant)
    }
}

/// Reads one quality variant and attaches its prop textures from the catalog.
///
/// # Errors
///
/// Returns an error when the variant is not declared, any record fails to
/// decode or validate, a declared probe payload is missing, or the variant's
/// reflection captures are incomplete.
pub fn load_variant(
    path: &Path,
    manifest: &Manifest,
    quality: LightmapQuality,
    assets: &mut crate::engine::props::PropAssets,
) -> Result<LoadedVariant, String> {
    let file = super::archive::open_file(path)?;
    let mut reader = PackageReader::new(file).map_err(|error| error.to_string())?;
    decode_named_variant(&mut reader, manifest, quality, assets)
}

/// Reads one quality variant of an in-memory package.
///
/// # Errors
///
/// Returns the same errors as [`load_variant`].
pub fn load_variant_bytes(
    bytes: &[u8],
    manifest: &Manifest,
    quality: LightmapQuality,
    assets: &mut crate::engine::props::PropAssets,
) -> Result<LoadedVariant, String> {
    let mut reader = package_reader(bytes)?;
    decode_named_variant(&mut reader, manifest, quality, assets)
}

fn decode_named_variant<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    manifest: &Manifest,
    quality: LightmapQuality,
    assets: &mut crate::engine::props::PropAssets,
) -> Result<LoadedVariant, String> {
    // Semantics and variants can be read in separate operations. The archive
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
    let name = quality.name();
    let variant = manifest
        .variant(name)
        .ok_or_else(|| format!("package '{}' has no '{name}' variant", manifest.id))?;
    validate_playable_lighting(variant)
        .map_err(|error| format!("package '{}' variant '{name}': {error}", manifest.id))?;
    assets.synchronize_dependencies(&manifest.dependencies);
    decode_variant(reader, variant, quality, assets, Some(manifest))
}

/// Failed artifacts remain inspectable through the manifest. A player must
/// refuse them before attaching prepared data to the next world.
pub(crate) fn validate_playable_lighting(variant: &Variant) -> Result<(), String> {
    let Some(failure) = variant.lightmap_failure.as_deref() else {
        return Ok(());
    };
    if failure == super::NO_LIGHTMAP_CHARTS
        && variant.lightmap_quality != LightmapQuality::Off.name()
        && variant.entries.lightmaps.is_none()
        && variant.entries.lightmaps_meta.is_none()
    {
        return Ok(());
    }
    Err(format!(
        "prepared lighting failed ({failure}); re-export this map"
    ))
}

/// Applies the player’s prepared-lighting admission to an archive cache hit.
pub(crate) fn validate_cached_lighting<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    variant: &Variant,
) -> Result<(), String> {
    validate_playable_lighting(variant)?;
    if variant.lightmap_failure.is_none() {
        return Ok(());
    }
    let _scope = crate::engine::resources::admission_scope();
    // Currentness only needs receiver flags. Let the first parsed record and its
    // input retire before reconstructing the second.
    let mesh_has_receivers = {
        let bytes = reader.read_blob(&variant.entries.mesh, MAX_BINARY_BYTES)?;
        let mesh = crate::engine::resources::decode(&bytes, read_mesh)?;
        mesh_has_atlas_receivers(&mesh)
    };
    let props_have_receivers = {
        let bytes = super::shared_props::read_record(reader, &variant.entries.props)?;
        let props = crate::engine::resources::decode(&bytes, read_props)?;
        props_have_atlas_receivers(&props)
    };
    check_chartless_receivers(mesh_has_receivers || props_have_receivers)
}

/// Reattaches texture allocations for compiled material variants. Only semantic
/// catalog references are resolved here; geometry and lighting stay prepared.
fn material_variant_textures<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    manifest: &Manifest,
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
    let bytes = read_named_entry(reader, manifest, "semantics.json", MAX_SEMANTICS_BYTES)?;
    let level: LevelDef = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    let root = assets
        .root()
        .ok_or_else(|| "prop material variants require the installed asset bundle".to_string())?
        .to_path_buf();
    let catalog = crate::engine::loader::PropCatalog::load_from_path(&root.join("catalog.json"))
        .ok_or_else(|| "prop material variants require the installed catalog".to_string())?;
    // This secondary lookup needs only override materials. Do not decode all
    // architecture textures again while attaching a few timber/metal sheets.
    let mut material_level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"prop_materials","name":"Prop materials","spawn":{"x":0,"z":0}}"#,
    ).map_err(|error| error.to_string())?;
    material_level.props = level
        .props
        .into_iter()
        .filter(|prop| {
            !prop.material_overrides.is_empty()
                && catalog.get(&prop.model).model.is_some_and(|path| {
                    required.contains(
                        crate::engine::props::model_variant_identity(
                            &path,
                            &prop.material_overrides,
                        )
                        .as_str(),
                    )
                })
        })
        .collect();
    let first_material = material_level
        .props
        .iter()
        .flat_map(|prop| prop.material_overrides.values())
        .next()
        .cloned()
        .ok_or_else(|| "material variant references are empty".to_string())?;
    material_level.defaults.wall.clone_from(&first_material);
    material_level.defaults.floor.clone_from(&first_material);
    material_level.defaults.ceiling = first_material;
    let materials = crate::engine::materials::resolve_materials(
        &material_level,
        catalog.assets(),
        None,
        Some(&root),
        &mut crate::engine::materials::TextureCache::new(),
    )?;
    for prop in &material_level.props {
        if prop.material_overrides.is_empty() {
            continue;
        }
        let path = catalog
            .get(&prop.model)
            .model
            .ok_or_else(|| format!("unknown prop material variant model `{}`", prop.model))?;
        let identity =
            crate::engine::props::model_variant_identity(&path, &prop.material_overrides);
        if textures.contains_key(&identity) {
            continue;
        }
        let source = assets.resolve(&path)?;
        let images = crate::engine::render::override_prop_textures(
            &source,
            &prop.material_overrides,
            &materials,
        )?;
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

fn canonical_semantics<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    manifest: Option<&Manifest>,
    assets: &crate::engine::props::PropAssets,
) -> Result<Option<(LevelDef, crate::engine::loader::PropCatalog)>, String> {
    if let (Some(package_manifest), Some(root)) = (manifest, assets.root()) {
        let catalog_path = root.join("catalog.json");
        let bytes = read_named_entry(
            reader,
            package_manifest,
            "semantics.json",
            MAX_SEMANTICS_BYTES,
        )?;
        let level: LevelDef = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        Ok(
            crate::engine::loader::PropCatalog::load_from_path(&catalog_path)
                .map(|catalog| (level, catalog)),
        )
    } else {
        Ok(None)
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

fn share_prepared_props(
    props: &mut [PropMeshBatch],
    semantics: Option<&(LevelDef, crate::engine::loader::PropCatalog)>,
    assets: &mut crate::engine::props::PropAssets,
    lighting: &LevelLighting,
) -> Result<(), String> {
    if let Some((level, catalog)) = semantics {
        crate::engine::render::share_canonical_props(props, level, catalog, assets, lighting)?;
    }
    Ok(())
}

fn validate_chartless_receivers(
    variant: &Variant,
    mesh: &LevelMesh,
    props: &[PropMeshBatch],
) -> Result<(), String> {
    if variant.lightmap_failure.as_deref() == Some(super::NO_LIGHTMAP_CHARTS) {
        check_chartless_receivers(
            mesh_has_atlas_receivers(mesh) || props_have_atlas_receivers(props),
        )?;
    }
    Ok(())
}

fn mesh_has_atlas_receivers(mesh: &LevelMesh) -> bool {
    mesh.ranges
        .iter()
        .flat_map(|range| &range.vertices)
        .any(crate::engine::render::Vertex::is_lightmapped)
}

fn props_have_atlas_receivers(props: &[PropMeshBatch]) -> bool {
    props
        .iter()
        .flat_map(|batch| batch.vertices.iter())
        .any(|vertex| vertex.is_lightmapped())
}

fn check_chartless_receivers(has_receivers: bool) -> Result<(), String> {
    if has_receivers {
        return Err("chartless lighting has geometry that references an atlas".into());
    }
    Ok(())
}

fn decode_variant<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    variant: &Variant,
    quality: LightmapQuality,
    assets: &mut crate::engine::props::PropAssets,
    manifest: Option<&Manifest>,
) -> Result<LoadedVariant, String> {
    let mut timer = crate::engine::perf::loading::StageTimer::new("variant");
    let mesh_bytes = reader.read_blob(&variant.entries.mesh, MAX_BINARY_BYTES)?;
    timer.step("mesh-read");
    let mesh = crate::engine::resources::decode(&mesh_bytes, read_mesh)?;
    timer.step("mesh-parse");
    drop(mesh_bytes);
    let props_bytes = super::shared_props::read_record(reader, &variant.entries.props)?;
    timer.step("props-read-reconstruct");
    let mut props = crate::engine::resources::decode(&props_bytes, read_props)?;
    timer.step("props-parse");
    validate_chartless_receivers(variant, &mesh, &props)?;
    trace_prop_parse(&props, props_bytes.capacity());
    drop(props_bytes);
    let variant_textures = manifest.map_or_else(
        || Ok(std::collections::HashMap::new()),
        |package_manifest| material_variant_textures(reader, package_manifest, assets, &props),
    )?;
    assets.prepare_textures(
        props
            .iter()
            .filter(|batch| !variant_textures.contains_key(&batch.model))
            .map(|batch| batch.model.as_str()),
    )?;
    attach_prop_textures(&mut props, assets, &variant_textures);
    timer.step("prop-textures");
    let shared_semantics = canonical_semantics(reader, manifest, assets)?;
    let lighting_bytes = reader.read_blob(&variant.entries.lighting, MAX_LIGHTING_BYTES)?;
    let lighting = read_lighting(&lighting_bytes)?;
    drop(lighting_bytes);
    share_prepared_props(&mut props, shared_semantics.as_ref(), assets, &lighting)?;
    timer.step("prop-canonical-sharing");
    let static_light_off = match &variant.entries.static_light_off {
        Some(state) => {
            if state
                .fixtures
                .iter()
                .any(|index| lighting.fixture_light_index(*index).is_none())
            {
                return Err("static light state references a missing fixture".to_string());
            }
            let off_mesh = read_mesh(&reader.read_blob(&state.mesh, MAX_BINARY_BYTES)?)?;
            let mut batches = read_props(&super::shared_props::read_record(reader, &state.props)?)?;
            for batch in &mut batches {
                batch.textures = props
                    .iter()
                    .find(|source| source.model == batch.model)
                    .ok_or_else(|| "static light state references an unexpected model".to_string())?
                    .textures
                    .clone();
            }
            share_prepared_props(&mut batches, shared_semantics.as_ref(), assets, &lighting)?;
            Some(Arc::new(crate::engine::render::StaticLightState {
                fixtures: state.fixtures.clone(),
                mesh: off_mesh,
                batches,
            }))
        }
        None => None,
    };
    let collision_bytes = reader.read_blob(&variant.entries.collision, MAX_COLLISION_BYTES)?;
    let collision = crate::engine::resources::decode(&collision_bytes, read_collision)?;
    drop(collision_bytes);
    let navigation_bytes = reader.read_blob(&variant.entries.navigation, MAX_NAVIGATION_BYTES)?;
    let navigation = crate::engine::package::navigation::read_navigation(&navigation_bytes)?;
    drop(navigation_bytes);
    timer.step("lighting-collision-nav");
    let lightmaps = match (&variant.entries.lightmaps, &variant.entries.lightmaps_meta) {
        (Some(pages), Some(meta)) => {
            let page_bytes = reader.read_blob(pages, MAX_LIGHTMAP_ATLAS_BYTES)?;
            let meta_bytes = read_entry_checked(reader, meta, MAX_LIGHTMAP_METADATA_BYTES)?;
            Some(Arc::new(read_lightmaps_owned(&meta_bytes, page_bytes)?))
        }
        _ => None,
    };
    timer.step("lightmaps");
    let irradiance = match &variant.entries.irradiance {
        Some(entry) => {
            let bytes = reader.read_blob(entry, MAX_ENTRY_BYTES)?;
            let field = crate::engine::lighting::probes::ProbeField::read(&bytes)?;
            validate_probe_references(&field, lighting.rooms().len(), lighting.lights().len())?;
            Some(Arc::new(field))
        }
        None => None,
    };
    timer.step("irradiance");
    let probes = read_probes(reader, variant)?;
    timer.step("reflection-probes");
    Ok(LoadedVariant {
        static_light_off,
        lightmap_quality: quality,
        mesh,
        props,
        lighting,
        lightmaps,
        irradiance,
        collision,
        navigation,
        probes,
    })
}

pub(crate) fn validate_probe_references(
    field: &crate::engine::lighting::probes::ProbeField,
    rooms: usize,
    lights: usize,
) -> Result<(), String> {
    for probe in &field.probes {
        if probe.room >= 0_i32 && usize::try_from(probe.room).map_or(true, |room| room >= rooms) {
            return Err(format!(
                "irradiance probe references missing room {}",
                probe.room
            ));
        }
    }
    for source in field.runtime_direct_lights() {
        if usize::try_from(*source).map_or(true, |index| index >= lights) {
            return Err(format!(
                "irradiance probe references missing direct source {source}"
            ));
        }
    }
    for plane in &field.switchable_indirect {
        if usize::try_from(plane.light_index).map_or(true, |index| index >= lights) {
            return Err(format!(
                "irradiance probe references missing switched indirect source {}",
                plane.light_index
            ));
        }
    }
    Ok(())
}

fn read_probes<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    variant: &Variant,
) -> Result<ProbeCaptures, String> {
    let mut captures = ProbeCaptures::default();
    for payload in &variant.entries.probes {
        let positions = read_probe_positions(reader, payload)?;
        let mut chains = Vec::with_capacity(payload.cubemaps.len());
        for cubemap in &payload.cubemaps {
            let cube_bytes = reader.read_blob(cubemap, MAX_ENTRY_BYTES)?;
            chains.push(split_cube(&cube_bytes, payload.face_edge, payload.levels)?);
        }
        let capture = ProbeCapture {
            face_edge: payload.face_edge,
            levels: payload.levels,
            points: positions.points,
            chains,
        };
        match payload.face_edge {
            48 => captures.medium = Some(Arc::new(capture)),
            64 => captures.full = Some(Arc::new(capture)),
            other => {
                return Err(format!("unsupported probe face edge {other}"));
            }
        }
    }
    Ok(captures)
}

pub(crate) fn read_probe_positions<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    payload: &ProbePayload,
) -> Result<ProbePositions, String> {
    let positions_bytes = read_entry_checked(reader, &payload.positions, MAX_MATERIALS_BYTES)?;
    let positions = serde_json::from_slice(&positions_bytes)
        .map_err(|error| format!("probe positions record is not valid JSON: {error}"))?;
    validate_positions_record(&positions, payload)?;
    Ok(positions)
}

/// Validates one positions record against the manifest payload it belongs to.
///
/// Only the current prepared HDR mip-chain schema is accepted.
fn validate_positions_record(
    positions: &ProbePositions,
    payload: &ProbePayload,
) -> Result<(), String> {
    if positions.record_version != PROBE_POSITIONS_VERSION {
        return Err(format!(
            "probe positions record version {} is not supported",
            positions.record_version
        ));
    }
    if positions.face_edge != payload.face_edge || positions.levels != payload.levels {
        return Err("probe positions record does not match its payload".to_string());
    }
    if positions.points.is_empty() {
        return Err("probe positions record has no points".to_string());
    }
    if u32::try_from(positions.points.len()).unwrap_or(u32::MAX) != payload.count {
        return Err("probe positions count does not match the manifest".to_string());
    }
    for point in &positions.points {
        if !point.iter().all(|value| value.is_finite()) {
            return Err("probe position is non-finite".to_string());
        }
    }
    Ok(())
}

/// Decode the current linear binary16 reflection representation.
pub(crate) fn read_probe_image(bytes: &[u8]) -> Result<Ktx2Rgba16f, String> {
    ktx2::read_rgba16f(bytes)
}

/// Splits a decoded cube KTX2 into its full mip chain of six face buffers.
fn split_cube(bytes: &[u8], face_edge: u32, levels: u32) -> Result<Vec<[Vec<u8>; 6]>, String> {
    let image = read_probe_image(bytes)?;
    if image.faces != 6 || image.layers != 0 || image.edge != face_edge {
        return Err("probe cubemap shape does not match its payload".to_string());
    }
    split_cube_levels(&image, face_edge, levels)
}

/// Checks the decoded chain's level count and per-level byte length and splits
/// every level into six face buffers.
fn split_cube_levels(
    image: &Ktx2Rgba16f,
    face_edge: u32,
    levels: u32,
) -> Result<Vec<[Vec<u8>; 6]>, String> {
    if u32::try_from(image.levels.len()).unwrap_or(u32::MAX) != levels {
        return Err(format!(
            "probe cubemap has {} mip levels; the record says {levels}",
            image.levels.len()
        ));
    }
    let mut chain = Vec::with_capacity(image.levels.len());
    for (level, data) in image.levels.iter().enumerate() {
        let level_index = u32::try_from(level)
            .map_err(|error| format!("probe mip level is too large: {error}"))?;
        let level_edge = face_edge
            .checked_shr(level_index)
            .filter(|edge| *edge > 0)
            .ok_or_else(|| format!("probe cubemap has no mip level {level}"))?;
        let face_bytes = usize::try_from(level_edge)
            .map_err(|error| format!("probe face edge is too large: {error}"))?
            .checked_mul(
                usize::try_from(level_edge)
                    .map_err(|error| format!("probe face edge is too large: {error}"))?,
            )
            .and_then(|value| value.checked_mul(8))
            .ok_or_else(|| "probe face size overflows".to_string())?;
        if data.len() != face_bytes.saturating_mul(6) {
            return Err(format!(
                "probe cubemap level {level} holds {} bytes, expected {}",
                data.len(),
                face_bytes.saturating_mul(6)
            ));
        }
        let mut faces: Vec<Vec<u8>> = Vec::with_capacity(6);
        for face in data.chunks_exact(face_bytes) {
            faces.push(face.to_vec());
        }
        chain.push(faces.try_into().map_err(|incomplete_faces: Vec<Vec<u8>>| {
            format!(
                "probe cubemap holds {} faces instead of six",
                incomplete_faces.len()
            )
        })?);
    }
    Ok(chain)
}

/// Validates packaged captures against the emitted geometry and materials.
///
/// The player never captures probes, so a mismatched or incomplete payload is
/// a load error: installing the world without its reflections would silently
/// change what the level looks like.
///
/// # Errors
///
/// Returns an error when the routing expects probes and either face size is
/// absent, or the captured points do not match the routing's probe points.
pub fn validate_probe_captures(
    mesh: &LevelMesh,
    materials: &MaterialTable,
    probes: &ProbeCaptures,
) -> Result<(), String> {
    let state = crate::engine::render::MaterialRenderState::from_table(materials);
    let routing = crate::engine::render::routing_from_mesh(
        mesh,
        &state.reflections,
        materials.entries().len(),
    );
    if routing.probe_points.is_empty() {
        return Ok(());
    }
    if !probes.complete() {
        return Err(format!(
            "package is missing its reflection captures ({} probe point(s)); \
             rebuild it with the probe capture step",
            routing.probe_points.len()
        ));
    }
    for (face_edge, capture) in [
        (
            crate::engine::render::PROBE_FACE_SIZE_MEDIUM,
            probes.medium.as_ref(),
        ),
        (
            crate::engine::render::PROBE_FACE_SIZE_FULL,
            probes.full.as_ref(),
        ),
    ] {
        let Some(resident_capture) = capture else {
            return Err("package is missing a reflection capture face size".to_string());
        };
        if resident_capture.face_edge != face_edge
            || resident_capture.points.len() != routing.probe_points.len()
        {
            return Err("reflection capture shape does not match the emitted geometry".to_string());
        }
        for (captured, expected) in resident_capture.points.iter().zip(&routing.probe_points) {
            let close = captured
                .iter()
                .zip(expected.iter())
                .all(|(a, b)| (a - b).abs() <= 1.0e-3);
            if !close {
                return Err(
                    "reflection capture positions do not match the emitted geometry".to_string(),
                );
            }
        }
    }
    Ok(())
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

fn read_entry_checked<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    name: &str,
    limit: u64,
) -> Result<Vec<u8>, String> {
    let bytes = reader.read_entry(name, limit)?;
    if name.starts_with("blobs/") {
        let expected = crate::engine::package::hash::sha256_from_blob_name(name)
            .ok_or_else(|| format!("package blob '{name}' has no content hash"))?;
        let actual = crate::engine::package::hash::sha256_hex(&bytes);
        if expected != actual {
            return Err(format!(
                "package blob '{name}' has hash {actual}, its name says {expected}"
            ));
        }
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
            !level.acoustic_materials.is_empty()
                || level.rooms.iter().any(|room| {
                    room.acoustics != crate::engine::audio::acoustics::RoomAcoustics::default()
                }),
            "material-acoustics-v1",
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
}
