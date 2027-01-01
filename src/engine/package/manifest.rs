//! The package manifest: the bounded, inspectable index of a compiled map.
//!
//! The JSON manifest names the level and its single prepared world,
//! declares every archive entry with its size and SHA-256, and records the
//! content identities the package depends on. Decoders read the manifest
//! first and use it to bound every later read.

use serde::{Deserialize, Serialize};

use super::{FORMAT_VERSION, MAX_DEPENDENCIES};

pub(crate) const ORIENTED_WALLS: &str = "oriented-walls-v1";
pub(crate) const ORIENTED_COLLISION: &str = "oriented-collision";

/// Runtime capabilities a package may require.
///
/// A package that requires a capability outside this list is rejected by name:
/// the player must never guess at a payload it does not understand.
pub const KNOWN_CAPABILITIES: [&str; 50] = [
    crate::engine::game_mode::PROP_HUNT_CAPABILITY,
    ORIENTED_WALLS,
    crate::engine::rules::pistol::CAPABILITY,
    "player-tools-v1",
    "entity-health-rules-v1",
    "game-modes-v1",
    crate::engine::level::zombie_horde::RUNTIME_CAPABILITY,
    crate::engine::level::zombie_horde::ECONOMY_CAPABILITY,
    crate::engine::level::zombie_horde::PROGRESSION_CAPABILITY,
    "encounter-v1",
    "encounter-groups-v1",
    "shared-ai-v1",
    "zip-zstd-v1",
    "celestial-visuals-v1",
    "character-textures-v1",
    "miniature-pins-v1",
    "campaign-progress-v1",
    "campaign-reset-v1",
    "script-animation-v1",
    "actor-lifecycle-v1",
    "animated-door-v1",
    "animated-door-actions-v1",
    "tall-guest-v1",
    "whole-prey-v1",
    "feltling-v1",
    "elevators-v1",
    "water-motion-v1",
    "material-acoustics-v1",
    "level-audio-v1",
    "luau-v1",
    "scene-actions-v1",
    "live-cinematics-v1",
    "gameplay-checkpoints-v1",
    "world-observations-v1",
    "carry-assemblies-v1",
    "project-transitions-v1",
    crate::engine::entities::logic::CAPABILITY,
    "light-circuits-v1",
    "item-receipts-v1",
    "shadow-only-v1",
    "reverse-stairs-v1",
    crate::engine::escalator::CAPABILITY,
    crate::engine::electrical_panel::CAPABILITY,
    "geometry",
    "props",
    "props-shared-streams",
    "props-shared-streams-v2",
    "props-shared-streams-v4",
    "collision",
    "navigation",
];

/// One archive entry as the manifest describes it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackageEntry {
    /// Relative archive entry name (`blobs/<sha256>.<suffix>` or a named JSON
    /// record).
    pub name: String,
    /// Typed world record, shared segment, embedded image or source metadata.
    pub role: String,
    /// Uncompressed length in bytes.
    pub bytes: u64,
    /// Lowercase hex SHA-256 of the uncompressed bytes.
    pub sha256: String,
}

impl PackageEntry {
    /// Integrity and runtime decoding use the same typed read bounds.
    #[must_use]
    pub(crate) fn read_limit(&self) -> u64 {
        let named = match self.name.as_str() {
            "semantics.json" => super::MAX_SEMANTICS_BYTES,
            "materials.json" => super::MAX_MATERIALS_BYTES,
            "build-inputs.json" | "navigation-inputs.json" => super::MAX_MANIFEST_BYTES,
            _ => u64::MAX,
        };
        role_read_limit(&self.role).min(named)
    }
}

/// What one dependency is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DependencyKind {
    /// A prop/animation model (GLB) read from the installed asset root.
    Model,
    /// A surface/decal/fixture texture (PNG or WebP) read from the installed asset
    /// root.
    Texture,
    /// An installed recording or the catalogue and identities used to admit it.
    Audio,
    /// A texture embedded in the package itself.
    Embedded,
}

/// One content dependency of a package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageDependency {
    /// What kind of resource this is.
    pub kind: DependencyKind,
    /// Asset-root-relative path for installed dependencies, or the
    /// archive entry name for embedded dependencies.
    pub path: String,
    /// Lowercase hex SHA-256 of the resource bytes.
    pub sha256: String,
    /// Resource length in bytes.
    pub bytes: u64,
}

/// The sole world installed by every renderer preset.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldEntries {
    /// Static world mesh.
    pub mesh: String,
    /// Static prop batches blob.
    pub props: String,
    /// Static collision blob.
    pub collision: String,
    /// Exact upright static shapes, present only with directed wall runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oriented_collision: Option<String>,
    /// Navigation grid blob.
    pub navigation: String,
}

impl WorldEntries {
    /// Direct records decoded by the prepared reader. Only the prop recipe can
    /// name additional segments, which have their own size and hash checks.
    pub(crate) fn records(&self) -> impl Iterator<Item = (&str, &'static str)> {
        [
            (self.mesh.as_str(), "mesh"),
            (self.props.as_str(), "props"),
            (self.collision.as_str(), "collision"),
            (self.navigation.as_str(), "navigation"),
        ]
        .into_iter()
        .chain(
            self.oriented_collision
                .as_deref()
                .map(|name| (name, ORIENTED_COLLISION)),
        )
    }
}

/// The package manifest.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Schema identity; packages predating the revision reset must be recompiled.
    #[serde(default)]
    pub schema: String,
    /// Package format major version; must equal [`FORMAT_VERSION`].
    pub package_format: u32,
    /// Stable level id.
    pub id: String,
    /// Stable distributable identity (project ID for members of a project).
    pub package_id: String,
    /// Authored release of the distributable, independent of the game version.
    pub package_version: super::release::ReleaseVersion,
    /// Automatic Places build target. Never author-supplied compatibility claims.
    pub places_version: String,
    /// Display name.
    pub name: String,
    /// Author, `""` when unnamed.
    #[serde(default)]
    pub author: String,
    /// Authored visual-style and texture-filtering locks, independent of the
    /// player's saved settings. Omitted when the map locks neither.
    #[serde(
        default,
        skip_serializing_if = "crate::engine::level::PresentationLocks::is_unlocked"
    )]
    pub presentation: crate::engine::level::PresentationLocks,
    /// Compiler name and version that produced the package.
    #[serde(default)]
    pub created_by: String,
    /// Developer rebuild fingerprint.
    ///
    /// This is *not* a runtime contract: a different fingerprint means the
    /// package was prepared from different sources or parameters, which the
    /// developer `verify` command reports as stale. A player never rejects a
    /// package for a fingerprint mismatch.
    #[serde(default)]
    pub compiler_fingerprint: String,
    /// Capabilities the runtime must understand to interpret this package.
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    /// Content dependencies with their identities.
    #[serde(default)]
    pub dependencies: Vec<PackageDependency>,
    /// Every archive entry, with size and hash.
    #[serde(default)]
    pub entries: Vec<PackageEntry>,
    /// Renderer-independent prepared geometry and gameplay acceleration.
    pub world: WorldEntries,
}

impl Manifest {
    /// Parses a manifest and validates its structure against `archive_names`,
    /// the normalized names the archive actually carries.
    ///
    /// # Errors
    /// Returns an error when the input is malformed, out of bounds or unsupported.
    pub fn from_json(bytes: &[u8], archive_names: &[String]) -> Result<Self, String> {
        let manifest = Self::from_json_metadata(bytes, archive_names)?;
        super::release::admit_places_version(&manifest.places_version)?;
        Ok(manifest)
    }

    pub(crate) fn from_json_metadata(
        bytes: &[u8],
        archive_names: &[String],
    ) -> Result<Self, String> {
        let revision = revision(bytes)?;
        if revision != FORMAT_VERSION {
            return Err(rebuild_required(revision));
        }
        let manifest: Self = serde_json::from_slice(bytes).map_err(|error| {
            format!("invalid package manifest: {error}. Please recompile with the current Places editor.")
        })?;
        manifest.validate_metadata(archive_names)?;
        Ok(manifest)
    }

    /// Structural validation, independent of payload decoding.
    ///
    /// # Errors
    /// Returns an error when the input is malformed, out of bounds or unsupported.
    pub fn validate(&self, archive_names: &[String]) -> Result<(), String> {
        self.validate_metadata(archive_names)?;
        super::release::admit_places_version(&self.places_version)
    }

    fn validate_metadata(&self, archive_names: &[String]) -> Result<(), String> {
        if self.schema != super::PACKAGE_SCHEMA {
            return Err(
                "unsupported package schema; recompile this map with the current Places Editor"
                    .to_string(),
            );
        }
        if self.package_format != FORMAT_VERSION {
            return Err(rebuild_required(self.package_format));
        }
        validate_identity("id", &self.id, 128)?;
        validate_identity("package_id", &self.package_id, 128)?;
        validate_identity("places_version", &self.places_version, 128)?;
        validate_display_identity(&self.name, &self.author)?;
        for capability in &self.required_capabilities {
            if !KNOWN_CAPABILITIES.contains(&capability.as_str()) {
                return Err(format!(
                    "package requires the unsupported capability '{capability}'"
                ));
            }
        }
        validate_records(&self.entries, &self.dependencies, archive_names)?;
        self.validate_world_entry("semantics", "semantics.json")?;
        for (name, role) in self.world.records() {
            self.validate_world_entry(role, name)?;
        }
        let count = self
            .required_capabilities
            .iter()
            .filter(|key| key.as_str() == ORIENTED_WALLS)
            .count();
        if count != usize::from(self.world.oriented_collision.is_some()) {
            return Err(format!(
                "{ORIENTED_WALLS} must be declared exactly once with its collision record"
            ));
        }
        let mut collision_bytes = 0_u64;
        for entry in &self.entries {
            let name = &entry.name;
            if matches!(entry.role.as_str(), "collision" | ORIENTED_COLLISION) {
                collision_bytes = collision_bytes
                    .checked_add(entry.bytes)
                    .filter(|&n| n <= super::MAX_COLLISION_BYTES)
                    .ok_or("Combined collision records exceed the static collision budget")?;
            }
            let limit = entry.read_limit();
            if entry.bytes > limit {
                return Err(format!(
                    "Package entry '{name}' exceeds its typed bound (limit {limit})"
                ));
            }
            let valid = match entry.role.as_str() {
                "mesh" => *name == self.world.mesh,
                "props" => *name == self.world.props,
                "collision" => *name == self.world.collision,
                ORIENTED_COLLISION => self.world.oriented_collision.as_ref() == Some(name),
                "navigation" => *name == self.world.navigation,
                "semantics" => name == "semantics.json",
                "materials" => name == "materials.json",
                "compiler-inputs" => matches!(
                    name.as_str(),
                    "build-inputs.json" | "navigation-inputs.json"
                ),
                "texture" | "props-shared" => name.starts_with("blobs/"),
                _ => false,
            };
            if !valid {
                return Err(format!(
                    "Unexpected package record '{name}' with role '{}'",
                    entry.role
                ));
            }
        }
        Ok(())
    }

    /// The declared entry with `name`, if any.
    #[must_use]
    pub fn entry(&self, name: &str) -> Option<&PackageEntry> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    /// Serializes the manifest as pretty JSON with a trailing newline.
    ///
    /// # Errors
    /// Returns an error when the input is malformed, out of bounds or unsupported.
    pub fn to_json(&self) -> Result<Vec<u8>, String> {
        let mut bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| format!("could not serialize manifest: {error}"))?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Common matching descriptor using the runtime's canonical content identity.
    /// # Errors
    /// Returns a manifest serialization error.
    pub fn descriptor(&self) -> Result<super::release::PackageDescriptor, String> {
        Ok(super::release::PackageDescriptor {
            package_id: self.package_id.clone(),
            package_version: self.package_version,
            places_version: self.places_version.clone(),
            project: false,
            member_ids: vec![self.id.clone()],
            content_hash: super::world::manifest_identity(self)?,
        })
    }

    fn validate_world_entry(&self, role: &str, name: &str) -> Result<(), String> {
        let Some(entry) = self.entry(name) else {
            return Err(format!("world {role} entry '{name}' is not declared"));
        };
        if entry.role != role {
            return Err(format!(
                "entry '{name}' has role '{}' but is referenced as {role}",
                entry.role
            ));
        }
        Ok(())
    }
}

fn role_read_limit(role: &str) -> u64 {
    match role {
        "semantics" => super::MAX_SEMANTICS_BYTES,
        "materials" => super::MAX_MATERIALS_BYTES,
        "compiler-inputs" => super::MAX_MANIFEST_BYTES,
        "mesh" | "props" => super::MAX_BINARY_BYTES,
        "props-shared" => super::shared_props::MAX_SHARED_PROPS_SEGMENT_BYTES,
        "collision" | ORIENTED_COLLISION => super::MAX_COLLISION_BYTES,
        "navigation" => super::MAX_NAVIGATION_BYTES,
        "texture" => super::MAX_TEXTURE_BYTES,
        _ => super::MAX_ENTRY_BYTES,
    }
}

fn rebuild_required(revision: u32) -> String {
    format!(
        "Map package format {revision} is incompatible with format {FORMAT_VERSION}. Open the original project or source-bearing package in the Places editor and rebuild or export it again."
    )
}

pub(super) fn revision(bytes: &[u8]) -> Result<u32, String> {
    #[derive(Deserialize)]
    struct Revision {
        package_format: u32,
    }
    serde_json::from_slice::<Revision>(bytes)
        .map(|header| header.package_format)
        .map_err(|error| format!("Invalid package manifest: {error}. Please recompile with the current Places editor."))
}

pub(super) fn validate_records(
    entries: &[PackageEntry],
    dependencies: &[PackageDependency],
    archive_names: &[String],
) -> Result<(), String> {
    if dependencies.len() > MAX_DEPENDENCIES {
        return Err(format!(
            "package declares {} dependencies (limit {MAX_DEPENDENCIES})",
            dependencies.len()
        ));
    }
    if entries.len() > 511 {
        return Err("Single-map package exceeds 512 entries".into());
    }
    if entries.is_empty() {
        return Err("package manifest lists no entries".to_string());
    }
    // Every declared entry must exist in the archive exactly once, and
    // every archive entry must be declared: an undeclared entry is either
    // a mistake or data the reader must not trust.
    for name in archive_names {
        if name == "manifest.json" {
            continue;
        }
        if !entries.iter().any(|entry| entry.name == *name) {
            return Err(format!(
                "archive entry '{name}' is not declared in the manifest"
            ));
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    for entry in entries {
        if super::normalize_entry_name(&entry.name).as_deref() != Some(entry.name.as_str()) {
            return Err(format!("manifest entry name '{}' is not safe", entry.name));
        }
        if !seen.insert(entry.name.as_str()) {
            return Err(format!("manifest declares entry '{}' twice", entry.name));
        }
        if archive_names
            .binary_search_by(|name| name.as_str().cmp(entry.name.as_str()))
            .is_err()
        {
            return Err(format!(
                "manifest entry '{}' is missing from the archive",
                entry.name
            ));
        }
        validate_sha256("entry", &entry.name, &entry.sha256)?;
        if entry.name.starts_with("blobs/") {
            let content_hash = super::hash::sha256_from_blob_name(&entry.name)
                .ok_or_else(|| format!("package blob '{}' has no content hash", entry.name))?;
            if content_hash != entry.sha256 {
                return Err(format!(
                    "package blob '{}' content hash disagrees with the manifest",
                    entry.name
                ));
            }
        }
        if !entry.role.is_empty() && entry.role.len() > 32 {
            return Err(format!("entry '{}' has an invalid role", entry.name));
        }
    }
    let mut dependency_ids = std::collections::BTreeSet::new();
    for dependency in dependencies {
        if !dependency_ids.insert((dependency.kind, dependency.path.to_ascii_lowercase())) {
            return Err(format!("package repeats dependency '{}'", dependency.path));
        }
        if super::normalize_entry_name(&dependency.path).as_deref()
            != Some(dependency.path.as_str())
        {
            return Err(format!(
                "dependency path '{}' is not a safe relative path",
                dependency.path
            ));
        }
        validate_sha256("dependency", &dependency.path, &dependency.sha256)?;
    }
    Ok(())
}

/// The authored display identity is copied directly into the package header.
pub(crate) fn validate_display_identity(name: &str, author: &str) -> Result<(), String> {
    validate_identity("name", name, 256)?;
    validate_optional_identity("author", author, 256)
}

/// A bounded, printable, optional identity string (an unnamed author is
/// ordinary content, not malformed).
fn validate_optional_identity(what: &str, value: &str, max: usize) -> Result<(), String> {
    if value.len() > max {
        return Err(format!("package {what} is longer than {max} bytes"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("package {what} contains control characters"));
    }
    Ok(())
}

/// A bounded, printable level identity string.
pub(super) fn validate_identity(what: &str, value: &str, max: usize) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("package {what} is empty"));
    }
    if value.len() > max {
        return Err(format!("package {what} is longer than {max} bytes"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("package {what} contains control characters"));
    }
    Ok(())
}

/// A lowercase 64-character hex SHA-256.
pub(super) fn validate_sha256(what: &str, name: &str, value: &str) -> Result<(), String> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format!("{what} '{name}' has an invalid SHA-256"));
    }
    Ok(())
}
