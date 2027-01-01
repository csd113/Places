use crate::engine::level::LevelDef;
use crate::engine::materials::MaterialTable;
use std::path::PathBuf;
use std::sync::Arc;

mod manager;
mod map_zip;
pub(crate) use manager::MenuCards;
pub use manager::{ImportCounts, ImportOutcome, ImportedPackage, LevelManager};
pub(crate) use map_zip::is_zip as is_map_zip;
mod validation;
pub(super) use validation::props::validate_prop_physics;
pub(super) use validation::validate_play_layout;
pub(crate) use validation::{BindingRole, BindingTarget, binding_targets, named_spawn_ids};
pub use validation::{MAX_LIFETIME_SECONDS, validate_level};
pub(crate) use validation::{
    authored_audio_references, point_buried_in_wall, script_calls, validate_admitted_visit,
    validate_installed_audio, validate_installed_level, validate_live_level_assets,
};
pub(crate) use validation::{collect_sequence_owners, validation_has_checkpoints};

/// Re-exported so the rest of the crate keeps its historical import paths.
pub use crate::engine::materials::{
    RawImage, TextureCache, decode_png, encode_png, parse_materials_json,
};

pub use crate::engine::materials::fixture_sheets::{ResolvedFixtureSheet, resolve_fixture_sheets};
pub use crate::engine::props::catalog::{PropCatalog, PropCatalogEntry};

/// Source type of an installed level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LevelSourceType {
    /// A compiled package below the read-only bundled `assets/levels/`
    /// directory.
    Bundled,
    /// A compiled package installed in the writable drop-in `levels/`
    /// directory (or copied there by the Import action).
    Installed,
}

impl LevelSourceType {
    /// Stable lower-case label, used by `--list-levels` and the diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bundled => "bundled",
            Self::Installed => "installed",
        }
    }
}

/// Discovered level entry for level selection menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LevelEntry {
    pub id: String,
    pub name: String,
    pub author: String,
    pub source_type: LevelSourceType,
    pub path: PathBuf,
    /// File identity captured by guarded discovery of a retained LAN archive.
    pub(crate) retained_file: Option<Arc<crate::engine::package::world::PackageFileIdentity>>,
}

/// A validated, fully loaded level ready for gameplay.
///
/// `materials` is the level's resolved surface material table: every material
/// id the level references, with its decoded PNG, tiling and tint.
/// `light_sheets` resolves fitted artwork at each fixture ordinal. Placements
/// share decoded images, and a missing sheet uses the renderer's white fallback.
#[derive(Clone, Debug)]
pub struct LoadedLevel {
    /// Project scope captured with the loaded semantics, never inferred from a replacement file.
    pub project_id: Option<String>,
    /// Optional authored map title from the admitted project index.
    pub project_map_name: Option<String>,
    /// Canonical manifest identity read with these semantics. Compiler capture
    /// worlds have no package yet; runtime worlds always carry this identity.
    pub package_identity: Option<String>,
    pub catalog: Arc<PropCatalog>,
    pub(crate) prop_hunt: Option<Arc<crate::engine::prop_hunt::Forms>>,
    pub level: LevelDef,
    pub materials: MaterialTable,
    pub light_sheets: Vec<ResolvedFixtureSheet>,
    pub entry: LevelEntry,
}

impl LoadedLevel {
    pub(crate) fn display_name(&self) -> &str {
        self.project_map_name.as_deref().unwrap_or(&self.level.name)
    }
}

/// Parses `#rrggbb` (or bare `rrggbb`) into 0..1 RGB components.
///
/// The parser lives with the catalog that stores those colours
/// ([`crate::engine::assets`]); this re-export keeps the level loader's existing call
/// sites unchanged.
pub use crate::engine::assets::parse_hex_color;
