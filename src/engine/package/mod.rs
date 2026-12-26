//! The compiled Places map package (`.placesmap`).
//!
//! A package is a ZIP archive carrying an ordinary map or a project index of
//! shared ordinary-map views (see [`project`]). Each view has one semantic level record,
//! one prepared static mesh, prop batches, collision and navigation data,
//! and the asset identities the player verifies before use.
//!
//! ```text
//! manifest.json                     small JSON record: format, identity, entries, dependencies
//! semantics.json                    the validated LevelDef (gameplay semantics only)
//! build-inputs.json                 compiler input identities used by verification
//! blobs/<sha256>.mesh               static geometry, binary
//! blobs/<sha256>.props              transformed static prop batches, binary
//! blobs/<sha256>.collision          compile-time static collision record, binary
//! blobs/<sha256>.navigation         compile-time baked navigation grid, binary
//! blobs/<sha256>.{png,webp}         embedded texture pixels (community packages)
//! ```
//!
//! Each blob name contains the SHA-256 of its uncompressed bytes. Readers
//! verify it before decoding. Project members can address one shared record.
//!
//! # Contract rules
//!
//! * **Prepared content.** Geometry is never compiled during play. Explicit
//!   luau-v1 snapshots run only through the bounded shared scripting host; no
//!   arbitrary native tools or filesystem script loading are available.
//! * **Bounded before use.** Every archive entry, count, dimension, hash and
//!   aggregate is bounded from the manifest and from hard per-subsystem caps
//!   before an allocation or a decode happens. A package that exceeds a bound
//!   is rejected with a named error, never truncated or skipped.
//! * **One playable version.** [`FORMAT_VERSION`] is the sole runtime format.
//!   Source recovery can check a superseded project's metadata separately.
//!   Developer fingerprints remain independent of runtime admission.
//! * **No ambient state.** Paths inside a package are relative entry names.
//!   Absolute paths, drive letters, UNC names, `..` traversal, links and
//!   duplicate normalized names are rejected at open.
//!
//! The writer lives in the same module tree so the compiler and the player can
//! never drift: the writer produces exactly what the reader accepts, and both
//! share the validation boundaries exercised in `src/engine/tests/package_loading.rs`.

pub mod archive;
pub mod binary;
pub mod catalog_inputs;
pub mod collision;
pub(crate) mod dependencies;
pub mod hash;
pub mod manifest;
pub mod mesh;
pub mod navigation;
pub mod project;
pub mod props;
pub mod release;
pub mod shared_props;
pub mod world;

use std::path::Path;

pub use archive::{PackageReader, normalize_entry_name};
pub use manifest::{DependencyKind, Manifest, PackageDependency, PackageEntry, WorldEntries};

/// The one accepted package format major version.
///
/// Players reject any other revision with instructions to rebuild.
pub const FORMAT_VERSION: u32 = 3;

/// Mandatory schema identity rejecting packages predating the revision reset.
pub const PACKAGE_SCHEMA: &str = "places-map";

/// Largest accepted `manifest.json`, in bytes.
pub const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;

/// Largest accepted `semantics.json`, in bytes.
pub const MAX_SEMANTICS_BYTES: u64 = 64 * 1024 * 1024;

/// Largest accepted `materials.json`, in bytes.
pub const MAX_MATERIALS_BYTES: u64 = 16 * 1024 * 1024;

/// Largest accepted archive entry, in bytes (decompressed).
pub const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

/// Largest accepted sum of decompressed ordinary-map entry bytes.
pub const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

/// Largest accepted sum of decompressed records in a complete project.
///
/// Each virtual ordinary map retains [`MAX_TOTAL_BYTES`]; the larger outer
/// allowance requires a validated project index and never changes typed limits.
pub const MAX_PROJECT_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Largest accepted number of archive entries.
pub const MAX_ENTRIES: usize = 8192;

/// Largest accepted number of declared dependencies.
pub const MAX_DEPENDENCIES: usize = 4096;

/// Largest accepted embedded texture payload, in bytes.
pub const MAX_TEXTURE_BYTES: u64 = 64 * 1024 * 1024;

/// Largest accepted static mesh vertex count.
///
/// Mirrors the level format's own vertex budget so a compiled package can
/// never admit more geometry than the authoring pipeline can describe.
pub const MAX_MESH_VERTICES: u64 = crate::engine::level::MAX_LEVEL_VERTICES;

/// Largest accepted static mesh index count.
///
/// Six indices per quad over the level's geometry budget.
pub const MAX_MESH_INDICES: u64 = 6 * MAX_MESH_VERTICES;

/// Largest accepted material index in one mesh range.
///
/// Mirrors the level's own explicit material budget
/// ([`crate::engine::level::MAX_LEVEL_MATERIALS`]) so a package can never name a
/// material the level format would have refused. The sentinel
/// [`crate::engine::render::MATERIAL_NONE`] is always accepted.
///
/// Keep this literal aligned with [`crate::engine::level::MAX_LEVEL_MATERIALS`]:
/// `TryFrom` is not const-stable, so the checked conversion cannot be expressed
/// in the constant itself.
pub const MAX_MESH_MATERIALS: u32 = 131_072;

/// Largest accepted number of mesh ranges.
pub const MAX_MESH_RANGES: usize = 1 << 20;

/// Largest accepted number of prop batches.
pub const MAX_PROP_BATCHES: usize = 1 << 20;

/// Largest accepted number of prop submeshes in one batch.
pub const MAX_PROP_SUBMESHES: usize = 4096;

/// Largest accepted number of vertices in one prop batch.
pub const MAX_PROP_BATCH_VERTICES: u64 = 1 << 24;

/// Largest accepted binary geometry payload, in bytes.
pub const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;

/// Largest accepted collision record, in bytes.
pub const MAX_COLLISION_BYTES: u64 = 128 * 1024 * 1024;

/// Largest accepted number of collision boxes in one record.
pub const MAX_COLLISION_BOXES: usize = 1 << 22;

/// Largest accepted serialized navigation record, in bytes.
pub const MAX_NAVIGATION_BYTES: u64 = 128 * 1024 * 1024;

/// Largest accepted navigation grid cell count.
pub const MAX_NAV_CELLS: usize = 1 << 21;

/// Largest accepted baked agent class count in one navigation record.
pub const MAX_NAV_CLASSES: usize = 8;

/// Largest accepted door portal count in one navigation record.
pub const MAX_NAV_PORTALS: usize = 256;

/// A package open/read error: the archive could not be opened at all.
#[derive(Debug)]
pub enum OpenError {
    /// The file could not be read.
    Io(String),
    /// The bytes are not a ZIP archive.
    NotArchive(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "could not read map package: {message}"),
            Self::NotArchive(message) => {
                write!(formatter, "file is not a valid map package: {message}")
            }
        }
    }
}

/// The extension of a compiled map package.
pub const PACKAGE_EXTENSION: &str = "placesmap";

/// True when `path` names a compiled map package.
#[must_use]
pub fn is_package_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == PACKAGE_EXTENSION)
}

pub(crate) mod semantics;
