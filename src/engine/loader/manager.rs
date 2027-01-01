//! Installed-level discovery, material resolution and transactional import.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{LevelEntry, LevelSourceType, LoadedLevel};
use crate::engine::level::LevelDef;
use crate::engine::materials::fixture_sheets::{ResolvedFixtureSheet, resolve_fixture_sheets};
use crate::engine::materials::{
    MaterialTable, PackMaterials, RawImage, TextureCache, resolve_materials,
};
use crate::engine::package::archive::{cleanup_failed_write, create_temporary};
use crate::engine::package::world::{self, OpenedPackage};
use crate::engine::props::catalog::PropCatalog;

/// Whether the validated incoming package changed the installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportOutcome {
    InstalledOrUpdated,
    Unchanged,
}

impl ImportOutcome {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::InstalledOrUpdated => "installed-or-updated",
            Self::Unchanged => "unchanged",
        }
    }
}

/// The installed entry point and publication outcome for one package.
#[derive(Debug)]
pub struct ImportedPackage {
    pub entry: LevelEntry,
    pub outcome: ImportOutcome,
}

/// Package counts for one scan of the import folders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportCounts {
    pub installed_or_updated: usize,
    pub unchanged: usize,
}

impl std::fmt::Display for ImportCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Installed or updated {} package(s). {} unchanged.",
            self.installed_or_updated, self.unchanged
        )
    }
}

/// Import transport budget: the project package budget plus generous ZIP
/// metadata and incompressible-deflate overhead. This bounds staging disk use
/// even when the source grows while copying or carries unused archive padding.
const MAX_IMPORT_BYTES: u64 = crate::engine::package::archive::MAX_PROJECT_TRANSPORT_BYTES;

/// Menu precedence of a source: bundled packages before installed ones.
const fn source_rank(source_type: LevelSourceType) -> u8 {
    match source_type {
        LevelSourceType::Bundled => 0,
        LevelSourceType::Installed => 1,
    }
}

fn ambiguous_installed_paths(
    discovered: &[(LevelEntry, Option<String>)],
    owners: &DiscoveryOwners,
) -> std::collections::BTreeSet<PathBuf> {
    // Conflicts exclude complete community paths. Bundled rows retain their
    // existing precedence, without exposing another release's hidden members.
    let mut level_owners =
        std::collections::BTreeMap::<String, std::collections::BTreeSet<PathBuf>>::new();
    for (entry, _) in discovered {
        let _inserted = level_owners
            .entry(entry.id.to_ascii_lowercase())
            .or_default()
            .insert(entry.path.clone());
    }
    owners
        .values()
        .chain(level_owners.values())
        .filter(|paths| paths.len() > 1)
        .flat_map(|paths| paths.iter().cloned())
        .collect()
}

type MenuImageCache = std::collections::BTreeMap<(PathBuf, String, String), Option<Arc<RawImage>>>;

/// One refresh's metadata snapshot, shared with the existing loading worker.
/// No semantic worlds, source files, thumbnail pixels or prepared records live here.
#[derive(serde::Serialize)]
struct MetadataReceipt {
    identity: String,
    version: crate::engine::package::release::ReleaseVersion,
    project: Option<crate::engine::project::ProjectManifest>,
}

const MAX_METADATA_RECEIPTS: usize = 64;
const MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;
type MetadataCache = BTreeMap<PathBuf, (Arc<MetadataReceipt>, usize)>;
type PackageScope = (String, Option<String>);
type DiscoveryOwners = std::collections::BTreeMap<PackageScope, BTreeSet<PathBuf>>;

struct DiscoveredMap {
    path: PathBuf,
    scope: PackageScope,
    entries: Vec<(LevelEntry, Option<String>)>,
    metadata: MetadataReceipt,
}

impl DiscoveredMap {
    fn new(
        path: PathBuf,
        source_type: LevelSourceType,
        result: world::DiscoveredPackage,
        retained_file: Option<Arc<world::PackageFileIdentity>>,
    ) -> Self {
        let (opened, package_index, identity) = result;
        let scope = (
            opened.manifest.package_id.to_ascii_lowercase(),
            package_index
                .is_none()
                .then(|| opened.manifest.id.to_ascii_lowercase()),
        );
        let entry = LevelEntry {
            id: opened.level.id,
            name: opened.level.name,
            author: opened.level.author,
            source_type,
            path: path.clone(),
            retained_file,
        };
        let project = package_index.map(|index| index.project);
        let entries = if let Some(index) = &project {
            index
                .levels
                .iter()
                .map(|level| {
                    let mut item = entry.clone();
                    item.id.clone_from(&level.id);
                    item.name = if level.id == index.entry_level {
                        index.name.clone()
                    } else {
                        let name = if level.display_name.is_empty() {
                            &level.id
                        } else {
                            &level.display_name
                        };
                        format!("{} / {name}", index.name)
                    };
                    let visible = !index.menu_entry_only || level.id == index.entry_level;
                    let name = visible.then(|| {
                        if level.id == index.entry_level {
                            index.name.clone()
                        } else if level.display_name.is_empty() {
                            level.id.clone()
                        } else {
                            level.display_name.clone()
                        }
                    });
                    (item, name)
                })
                .collect()
        } else {
            let name = entry.name.clone();
            vec![(entry, Some(name))]
        };
        Self {
            path,
            scope,
            entries,
            metadata: MetadataReceipt {
                identity,
                version: opened.manifest.package_version,
                project,
            },
        }
    }

    fn record(
        self,
        discovered: &mut Vec<(LevelEntry, Option<String>)>,
        receipts: &mut MetadataCache,
        owners: &mut DiscoveryOwners,
    ) {
        let _inserted = owners
            .entry(self.scope)
            .or_default()
            .insert(self.path.clone());
        LevelManager::retain_metadata(receipts, &self.path, &Arc::new(self.metadata));
        discovered.extend(self.entries);
    }
}

/// Material work can complete while a scoped variant worker borrows the same
/// semantic level. Move the level into its runtime owner only after the join.
pub struct LevelPixels {
    catalog: Arc<PropCatalog>,
    materials: MaterialTable,
    light_sheets: Vec<ResolvedFixtureSheet>,
}

impl LevelPixels {
    pub(crate) fn assemble(
        self,
        entry: LevelEntry,
        opened: OpenedPackage,
        identity: String,
    ) -> LoadedLevel {
        LoadedLevel {
            project_id: opened.project_id,
            project_map_name: opened.project_map_name,
            package_identity: Some(identity),
            catalog: self.catalog,
            prop_hunt: None,
            level: opened.level,
            materials: self.materials,
            light_sheets: self.light_sheets,
            entry,
        }
    }
}

/// A menu submission owns no package readers after the worker hands it back.
#[derive(Default)]
pub struct MenuCards {
    pub description: String,
    pub images: BTreeMap<usize, Arc<RawImage>>,
    stamps: Vec<(PathBuf, Option<world::PackageFileIdentity>)>,
}

impl MenuCards {
    pub fn current(&self) -> bool {
        self.stamps.iter().all(|(path, stamp)| {
            stamp
                .as_ref()
                .map_or_else(|| !path.is_file(), |file| file.matches_named_metadata(path))
        })
    }
}

/// Unified level loader and package manager.
pub struct LevelManager {
    assets_dir: PathBuf,
    levels_dir: PathBuf,
    import_dir: PathBuf,
    entries: Vec<LevelEntry>,
    menu_entries: Vec<LevelEntry>,
    menu_names: Vec<String>,
    menu_images: RefCell<MenuImageCache>,
    metadata: RefCell<MetadataCache>,
    prop_catalog: Arc<PropCatalog>,
    /// Decoded texture images shared across level loads (one decode per
    /// logical texture per session).
    texture_cache: RefCell<TextureCache>,
}

impl LevelManager {
    /// # Errors
    /// Returns the shared resource/storage configuration error.
    pub fn new() -> Result<Self, String> {
        let paths = crate::engine::paths::user()?;
        crate::engine::resources::checkpoint()?;
        let manager = Self::with_paths(
            crate::engine::paths::assets()?.join("levels"),
            paths.levels(),
            paths.imports(),
        );
        crate::engine::resources::checkpoint()?;
        Ok(manager)
    }

    #[must_use]
    pub fn with_paths(assets_dir: PathBuf, levels_dir: PathBuf, import_dir: PathBuf) -> Self {
        let mut manager = Self {
            assets_dir,
            levels_dir,
            import_dir,
            entries: Vec::new(),
            menu_entries: Vec::new(),
            menu_names: Vec::new(),
            menu_images: RefCell::new(std::collections::BTreeMap::new()),
            metadata: RefCell::new(MetadataCache::new()),
            prop_catalog: Arc::new(PropCatalog::load_default()),
            texture_cache: RefCell::new(TextureCache::new()),
        };
        manager.refresh();
        manager
    }

    /// Independent mutable discovery/image caches over one immutable catalog.
    /// Bootstrap needs UI and worker handles, never a second catalog read.
    pub(crate) fn fork_for_loading(&self) -> Self {
        Self {
            assets_dir: self.assets_dir.clone(),
            levels_dir: self.levels_dir.clone(),
            import_dir: self.import_dir.clone(),
            entries: self.entries.clone(),
            menu_entries: self.menu_entries.clone(),
            menu_names: self.menu_names.clone(),
            menu_images: RefCell::new(std::collections::BTreeMap::new()),
            metadata: RefCell::new(self.metadata.borrow().clone()),
            prop_catalog: Arc::clone(&self.prop_catalog),
            texture_cache: RefCell::new(TextureCache::new()),
        }
    }

    /// Every installed member, including internal maps hidden from Explore.
    #[must_use]
    pub fn entries(&self) -> &[LevelEntry] {
        &self.entries
    }

    /// Playable menu rows; internal project members remain in [`Self::entries`].
    #[must_use]
    pub fn menu_entries(&self) -> &[LevelEntry] {
        &self.menu_entries
    }

    #[must_use]
    pub fn get_menu_entry(&self, index: usize) -> Option<&LevelEntry> {
        self.menu_entries.get(index)
    }

    #[must_use]
    pub fn menu_thumbnail(&self, index: usize) -> Option<Arc<RawImage>> {
        self.menu_cards(index, &[index]).images.remove(&index)
    }

    pub fn menu_description(&self, index: usize) -> String {
        self.menu_cards(index, &[]).description
    }

    /// A submission checks each visible package once, including all of its
    /// sibling rows and the selected description. Discard failed file reads.
    pub(crate) fn menu_cards(&self, selected: usize, rows: &[usize]) -> MenuCards {
        let _work = crate::engine::perf::workload::span("menu_cards", rows.len());
        let mut cards = MenuCards::default();
        let selection = self.get_menu_entry(selected);
        let mut seen = BTreeSet::new();
        for entry in selection
            .into_iter()
            .chain(rows.iter().filter_map(|&row| self.get_menu_entry(row)))
        {
            if !seen.insert(&entry.path) {
                continue;
            }
            if crate::engine::resources::checkpoint().is_err() {
                break;
            }
            let path = &entry.path;
            let cached = self
                .metadata
                .borrow()
                .get(path)
                .map(|(receipt, _)| Arc::clone(receipt));
            let snapshot = world::read_cards(
                entry,
                cached.as_ref().map(|r| r.identity.as_str()),
                |reader, card| {
                    let mut images = Vec::new();
                    for &slot in rows {
                        if let Some(row) = self.get_menu_entry(slot).filter(|row| row.path == *path)
                            && let Some(image) = self.card_image(reader, &card, row)
                        {
                            images.push((slot, image));
                        }
                    }
                    let receipt = Arc::new(MetadataReceipt {
                        identity: card.identity,
                        version: card.version,
                        project: card.project.map(|index| index.project),
                    });
                    (images, receipt)
                },
            );
            if let Ok(((images, receipt), stamp)) = snapshot {
                cards.images.extend(images);
                cards.stamps.push((path.clone(), Some(stamp)));
                if cached.is_none_or(|previous| previous.identity != receipt.identity) {
                    Self::retain_metadata(&mut self.metadata.borrow_mut(), path, &receipt);
                }
                if let Some(row) = selection.filter(|row| row.path == *path) {
                    cards.description = Self::describe(row, Some(&receipt));
                }
            } else {
                cards
                    .stamps
                    .push((path.clone(), world::PackageFileIdentity::capture(path).ok()));
                if let Some(row) = selection.filter(|row| row.path == *path) {
                    cards.description = Self::describe(row, None);
                }
            }
        }
        cards
    }

    fn card_image(
        &self,
        reader: &mut crate::engine::package::PackageReader<&mut fs::File>,
        info: &world::DiscoveredCard,
        entry: &LevelEntry,
    ) -> Option<Arc<RawImage>> {
        let key = (entry.path.clone(), entry.id.clone(), info.identity.clone());
        let mut cache = self.menu_images.borrow_mut();
        if let Some(cached) = cache.get(&key) {
            return cached.clone();
        }
        let image = match crate::engine::package::project::read_thumbnail(
            reader,
            info.project.as_ref(),
            &entry.id,
        ) {
            Ok(image) => image.map(Arc::new),
            Err(error) => {
                crate::engine::resources::checkpoint().ok()?;
                crate::engine::logging::warn_once(
                    format!("thumbnail:{}:{}", entry.path.display(), entry.id),
                    format!("[menu] {} thumbnail: {error}; using fallback", entry.id),
                );
                None
            }
        };
        if cache.len() >= 8 {
            cache.clear();
        }
        drop(cache.insert(key, image.clone()));
        image
    }

    fn describe(entry: &LevelEntry, receipt: Option<&MetadataReceipt>) -> String {
        let description = receipt
            .and_then(|metadata| metadata.project.as_ref())
            .and_then(|project| {
                project.level(Some(&entry.id)).ok().map(|level| {
                    if level.description.trim().is_empty() && entry.id == project.entry_level {
                        project.description.as_str()
                    } else {
                        level.description.as_str()
                    }
                })
            })
            .unwrap_or_default();
        let version =
            receipt.map_or_default(|metadata| format!("\nPackage version {}", metadata.version));
        if description.trim().is_empty() {
            format!(
                "{}\n\nA place to explore at your own pace.\n\nBy {}{version}",
                entry.name,
                if entry.author.is_empty() {
                    "an independent creator"
                } else {
                    &entry.author
                }
            )
        } else {
            format!(
                "{}\n\n{}\n\nBy {}{version}",
                entry.name, description, entry.author
            )
        }
    }

    pub(crate) fn menu_names(&self) -> Vec<String> {
        self.menu_names.clone()
    }

    fn retain_metadata(cache: &mut MetadataCache, path: &Path, receipt: &Arc<MetadataReceipt>) {
        drop(cache.remove(path));
        if cache.len() >= MAX_METADATA_RECEIPTS {
            return;
        }
        let Ok(encoded) = serde_json::to_vec(receipt.as_ref()) else {
            return;
        };
        let charge = encoded.len();
        let bytes = cache.values().fold(charge, |total, (_, retained)| {
            total.saturating_add(*retained)
        });
        if bytes <= MAX_METADATA_BYTES {
            drop(cache.insert(path.to_path_buf(), (Arc::clone(receipt), charge)));
        }
    }

    #[cfg(feature = "visual-diagnostics")]
    pub(crate) fn diagnostic_cached_images(&self) -> serde_json::Value {
        let mut diagnostics = self.texture_cache.borrow().diagnostic_retention();
        let receipts = self.metadata.borrow();
        let encoded_bytes = receipts
            .values()
            .fold(0_usize, |total, (_, charge)| total.saturating_add(*charge));
        if let Some(object) = diagnostics.as_object_mut() {
            drop(object.insert("metadata_receipts".into(), serde_json::json!({
                "entries": receipts.len(), "encoded_bytes": encoded_bytes,
                "entry_bound": MAX_METADATA_RECEIPTS, "encoded_byte_bound": MAX_METADATA_BYTES,
                "scope": "Immutable metadata receipts share Arcs across UI/loader snapshots; encoded charge excludes path/map/Arc overhead and is not process RSS or an exact heap count. No worlds or decoded images are retained by these receipts."
            })));
        }
        diagnostics
    }

    /// Drops optional decoded map-image ownership when returning to the menu.
    pub(crate) fn release_cached_images(&self) {
        *self.texture_cache.borrow_mut() = TextureCache::new();
    }

    /// Prop catalog used to resolve placed props.
    #[must_use]
    pub fn prop_catalog(&self) -> &PropCatalog {
        &self.prop_catalog
    }

    #[must_use]
    pub fn get_entry(&self, idx: usize) -> Option<&LevelEntry> {
        self.entries.get(idx)
    }

    /// Re-scans directories for installed compiled packages.
    ///
    /// Only `.placesmap` files are playable. Authoring sources (`*.json`,
    /// `*.zip`) are **silently skipped**: the canonical repository layout keeps
    /// every source beside its compiled package, the player never compiles and
    /// never reads a source, so a source is expected content rather than a
    /// problem to report. Opening a source explicitly (the Import action or the
    /// `import_file` API) still fails with the compiler command to run; that is
    /// an explicit request and stays actionable. A package that does not open
    /// or validate is skipped with one warning naming the file and the reason.
    ///
    /// Bundled and directly installed maps keep their usual precedence.
    /// Retained LAN downloads fill gaps in the catalog, preferring the newest
    /// release and using the digest path to break a tie.
    pub fn refresh(&mut self) {
        if let Err(error) = self.refresh_checked() {
            crate::engine::logging::info(format!("[levels] discovery stopped: {error}"));
        }
    }

    pub(crate) fn refresh_checked(&mut self) -> Result<(), String> {
        let _work = crate::engine::perf::workload::span("catalog_refresh", 1);
        crate::engine::resources::checkpoint()?;
        let mut discovered = Vec::new();
        let mut receipts = MetadataCache::new();
        let mut owners = DiscoveryOwners::new();
        Self::scan_package_dir(
            &self.assets_dir,
            LevelSourceType::Bundled,
            &mut discovered,
            &mut receipts,
            &mut owners,
        )?;
        Self::scan_package_dir(
            &self.levels_dir,
            LevelSourceType::Installed,
            &mut discovered,
            &mut receipts,
            &mut owners,
        )?;
        self.add_retained_downloads(&mut discovered, &mut receipts, &mut owners)?;
        crate::engine::resources::checkpoint()?;
        discovered.sort_by(|a, b| {
            source_rank(a.0.source_type)
                .cmp(&source_rank(b.0.source_type))
                .then_with(|| a.0.name.cmp(&b.0.name))
                .then_with(|| a.0.id.cmp(&b.0.id))
                .then_with(|| a.0.path.cmp(&b.0.path))
        });
        let mut unique: Vec<LevelEntry> = Vec::with_capacity(discovered.len());
        let ambiguous_paths = ambiguous_installed_paths(&discovered, &owners);
        self.menu_entries.clear();
        self.menu_names.clear();
        let mut accepted = BTreeMap::<String, usize>::new();
        for (entry, visible) in discovered {
            if entry.source_type == LevelSourceType::Installed
                && ambiguous_paths.contains(&entry.path)
            {
                Self::report_skipped_level(
                    &entry.path,
                    "Ambiguous duplicate installed map ID; remove the duplicate files before loading or updating",
                );
                continue;
            }
            let folded = entry.id.to_ascii_lowercase();
            if let Some(existing) = accepted.get(&folded).and_then(|index| unique.get(*index)) {
                crate::engine::logging::warn_once(
                    format!("level-duplicate:{}", entry.path.display()),
                    format!(
                        "[levels] {} has the same id '{}' as {}; keeping {}",
                        entry.path.display(),
                        entry.id,
                        existing.path.display(),
                        existing.path.display()
                    ),
                );
                continue;
            }
            let _previous = accepted.insert(folded, unique.len());
            if let Some(name) = visible {
                self.menu_names.push(name);
                self.menu_entries.push(entry.clone());
            }
            unique.push(entry);
        }

        self.entries = unique;
        *self.metadata.get_mut() = receipts;
        self.menu_images.get_mut().clear();
        Ok(())
    }

    /// Adds every `*.placesmap` directly below `dir` to `discovered`.
    fn scan_package_dir(
        dir: &Path,
        source_type: LevelSourceType,
        discovered: &mut Vec<(LevelEntry, Option<String>)>,
        receipts: &mut MetadataCache,
        owners: &mut DiscoveryOwners,
    ) -> Result<(), String> {
        crate::engine::resources::checkpoint()?;
        let read_dir = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                Self::report_skipped_level(dir, &format!("Cannot read map directory: {error}"));
                return Ok(());
            }
        };
        for result in read_dir {
            crate::engine::resources::checkpoint()?;
            let entry = match result {
                Ok(entry) => entry,
                Err(error) => {
                    Self::report_skipped_level(dir, &format!("Cannot enumerate maps: {error}"));
                    continue;
                }
            };
            let path = entry.path();
            if Self::is_authoring_source(&path) {
                // Expected content, not a problem: see `is_authoring_source`.
                continue;
            }
            if !crate::engine::package::is_package_path(&path) {
                continue;
            }
            match world::discover(&path) {
                Ok(package) => DiscoveredMap::new(path, source_type, package, None)
                    .record(discovered, receipts, owners),
                Err(error) => {
                    crate::engine::resources::checkpoint()?;
                    Self::report_skipped_level(&path, &error);
                }
            }
        }
        Ok(())
    }

    fn add_retained_downloads(
        &self,
        discovered: &mut Vec<(LevelEntry, Option<String>)>,
        receipts: &mut MetadataCache,
        owners: &mut DiscoveryOwners,
    ) -> Result<(), String> {
        use crate::engine::package::archive::{RETAINED_DOWNLOADS, visit_retained_downloads};
        use crate::engine::resources::{self, DecodeBudget};
        use std::time::Duration;

        const MAX_RETAINED_ROWS: usize = 1024;
        const MAX_RETAINED_DECODED: u64 = 128 * 1024 * 1024;
        const MAX_RETAINED_SCAN_TIME: Duration = Duration::from_secs(2);

        let budget = DecodeBudget::for_catalog_scan(MAX_RETAINED_SCAN_TIME, MAX_RETAINED_DECODED);
        let mut rows = 0_usize;
        let mut retained = Vec::new();
        let result = {
            let _scope = resources::enter(Some(Arc::clone(&budget)));
            visit_retained_downloads(&self.levels_dir, |path, file| {
                if budget.scan_budget_exhausted() {
                    return Ok(false);
                }
                match world::discover_retained(file) {
                    Ok((package, identity)) if !budget.scan_budget_exhausted() => {
                        let candidate = DiscoveredMap::new(
                            path,
                            LevelSourceType::Installed,
                            package,
                            Some(identity),
                        );
                        rows = rows.saturating_add(candidate.entries.len());
                        if rows > MAX_RETAINED_ROWS {
                            return Ok(false);
                        }
                        retained.push(candidate);
                    }
                    Ok(_) => return Ok(false),
                    Err(_) if budget.scan_budget_exhausted() => return Ok(false),
                    Err(error) => {
                        resources::checkpoint()?;
                        Self::report_skipped_level(&path, &error);
                    }
                }
                Ok(true)
            })
        };
        let directory = self.levels_dir.join(RETAINED_DOWNLOADS);
        match result {
            Ok(true) => Self::report_skipped_level(
                &directory,
                "Retained map listing reached its scan limit",
            ),
            Ok(false) => {}
            Err(error) => {
                resources::checkpoint()?;
                Self::report_skipped_level(&directory, &error);
                return Ok(());
            }
        }
        // Keep one complete package per ownership scope. In particular a LAN
        // copy must not make an existing ordinary project ambiguous.
        retained.sort_by(|a, b| {
            b.metadata
                .version
                .cmp(&a.metadata.version)
                .then_with(|| a.path.cmp(&b.path))
        });
        let mut used_ids: BTreeSet<_> = discovered
            .iter()
            .map(|(entry, _)| entry.id.to_ascii_lowercase())
            .collect();
        for candidate in retained {
            if owners.contains_key(&candidate.scope)
                || candidate
                    .entries
                    .iter()
                    .any(|(entry, _)| used_ids.contains(&entry.id.to_ascii_lowercase()))
            {
                continue;
            }
            used_ids.extend(
                candidate
                    .entries
                    .iter()
                    .map(|(entry, _)| entry.id.to_ascii_lowercase()),
            );
            candidate.record(discovered, receipts, owners);
        }
        Ok(())
    }

    /// True for an authoring source the player never plays and never reports.
    ///
    /// A level directory intentionally holds `.json` sources (and the occasional
    /// `.zip` authoring bundle) beside the `.placesmap` packages compiled from
    /// them. Discovery enumerates playable packages only and skips these
    /// silently; an explicit open of one is rejected with the compiler command
    /// by [`Self::import_file`].
    #[must_use]
    pub(crate) fn is_authoring_source(path: &Path) -> bool {
        path.extension()
            .is_some_and(|ext| ext == "json" || ext == "zip")
    }

    /// Reports one unreadable level file once per path.
    fn report_skipped_level(path: &Path, error: &str) {
        crate::engine::logging::warn_once(
            format!("level-skipped:{}", path.display()),
            format!("[levels] skipping {}: {error}", path.display()),
        );
    }

    /// Loads the first visible menu entry in deterministic discovery order.
    ///
    /// # Errors
    ///
    /// Returns the package's load error, or installation guidance when empty.
    pub fn load_default(&self) -> Result<LoadedLevel, String> {
        let entry = self.menu_entries.first().ok_or_else(|| {
            format!(
                "No maps installed. Put compiled .placesmap files in {} and choose Import levels.",
                self.import_dir.display()
            )
        })?;
        self.load_level(entry)
    }

    /// Resolves materials and fixture sheets for a validated package's level.
    ///
    /// The package carries the authoring-prepared semantics and the prepared
    /// world records; only the texture pixels come from the installed asset
    /// bundle, which the manifest identifies by content hash.
    ///
    /// # Errors
    ///
    /// Returns the named aggregate texture-budget rejection when the level's
    /// distinct decoded images exceed
    /// [`crate::engine::level::MAX_LEVEL_TEXTURE_BYTES`]. The check happens here,
    /// after resolution and before any GPU upload; the material *count* is
    /// already bounded by `validate_level`.
    fn resolve_pixels(&self, level: &LevelDef) -> Result<LevelPixels, String> {
        let materials = self.resolve_level_materials(level, None)?;
        crate::engine::materials::check_texture_budget(&materials)
            .map_err(|error| format!("level `{}`: {error}", level.id))?;
        let light_sheets = self.resolve_level_fixture_sheets(level, None, &materials)?;
        Ok(LevelPixels {
            catalog: Arc::clone(&self.prop_catalog),
            materials,
            light_sheets,
        })
    }

    /// Resolves a level's surface materials through the catalog and an optional
    /// pack, reporting every problem once with its level and material context.
    fn resolve_level_materials(
        &self,
        level: &LevelDef,
        pack: Option<&PackMaterials>,
    ) -> Result<MaterialTable, String> {
        let root = crate::engine::assets::resolve_asset_root();
        let mut cache = self.texture_cache.borrow_mut();
        cache.begin_level();
        let table = resolve_materials(
            level,
            self.prop_catalog.assets(),
            pack,
            root.as_deref(),
            &mut cache,
        )
        .map_err(|error| format!("level `{}`: {error}", level.id))?;
        if root.is_none() && !table.errors().is_empty() {
            // Without an asset root the missing-root report above already said
            // why every one of these failed; do not repeat it per material.
            crate::engine::logging::warn_once(
                format!("materials-no-root:{}", level.id),
                format!(
                    "[materials] {}: {} material(s) unresolved (no asset root; see above)",
                    level.id,
                    table.errors().len()
                ),
            );
            return Ok(table);
        }
        for error in table.errors() {
            crate::engine::logging::warn_once(
                format!("material:{}:{error}", level.id),
                format!("[materials] {}: {error}", level.id),
            );
        }
        Ok(table)
    }

    /// Resolves a level's fixture sheets through the catalog and an optional
    /// pack, logging every problem once with its fixture id in it.
    fn resolve_level_fixture_sheets(
        &self,
        level: &LevelDef,
        pack: Option<&PackMaterials>,
        materials: &MaterialTable,
    ) -> Result<Vec<ResolvedFixtureSheet>, String> {
        let mut cache = self.texture_cache.borrow_mut();
        resolve_fixture_sheets(
            level,
            self.prop_catalog.assets(),
            pack,
            &mut cache,
            materials,
        )
    }

    /// Loads a validated compiled level package.
    ///
    /// Declared asset dependencies must match the package's recorded size and
    /// hash; missing or changed dependencies reject the load. Unresolved
    /// semantic texture references without a declared dependency use the
    /// diagnostic material and a logged error.
    ///
    /// # Errors
    ///
    /// Returns a message when the package cannot be opened, its manifest or
    /// semantics fail validation, or the entry names a missing file.
    pub fn load_level(&self, entry: &LevelEntry) -> Result<LoadedLevel, String> {
        let opened = if entry.retained_file.is_some() {
            world::PackageRevision::inspect_entry(entry)
                .and_then(|(revision, _)| revision.open_level(&entry.path, &entry.id))
        } else {
            world::open_level(&entry.path, &entry.id)
        };
        let result = opened.and_then(|package| {
            let identity = world::manifest_identity(&package.manifest)?;
            Ok(self
                .resolve_pixels(&package.level)?
                .assemble(entry.clone(), package, identity))
        });
        // Resolution has finished (or failed); only bounded optional cache
        // ownership remains. A successful level keeps its own image Arcs.
        self.texture_cache.borrow_mut().begin_level();
        result
    }

    /// Resolves pixels from the same validated semantic snapshot used by the
    /// request's variant reader. No path/mtime or cross-request validity cache.
    pub(crate) fn resolve_opened_level(
        &mut self,
        entry: &LevelEntry,
        inputs: &world::PlayInputs,
    ) -> Result<LevelPixels, String> {
        let _work = crate::engine::perf::workload::span("pixels", 1);
        let result = if inputs.opened().level.id == entry.id {
            self.prop_catalog = Arc::clone(inputs.catalog());
            self.texture_cache
                .get_mut()
                .use_verified_images(inputs.textures());
            let resolved = self.resolve_pixels(&inputs.opened().level);
            self.texture_cache.get_mut().clear_verified_images();
            resolved
        } else {
            Err("Opened package does not describe the selected level".into())
        };
        self.texture_cache.borrow_mut().begin_level();
        result
    }

    /// Imports an external `.placesmap` package into the installed levels
    /// directory.
    ///
    /// Raw authoring sources are rejected with the explicit compiler command:
    /// the player never compiles a map.
    ///
    /// # Errors
    ///
    /// Returns a message when the source file does not exist, is not a package,
    /// exceeds the import byte budget, cannot be validated, or cannot be
    /// staged and atomically published in the installed levels directory.
    /// A failed import preserves the previous installed file.
    pub fn import_file(&mut self, source_path: &Path) -> Result<ImportedPackage, String> {
        let result = self.import_candidate(source_path);
        self.refresh();
        result
    }

    fn import_candidate(&self, source_path: &Path) -> Result<ImportedPackage, String> {
        if !source_path.exists() {
            return Err(format!(
                "Source file does not exist: {}",
                source_path.display()
            ));
        }
        let extension = source_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if !crate::engine::package::is_package_path(source_path) {
            if extension == "json" || extension == "zip" {
                return Err(format!(
                    "{} is an authoring source. Compile it first with \
                     `places-editor compile build {}` and import the resulting .placesmap",
                    source_path.display(),
                    source_path.display()
                ));
            }
            return Err(format!(
                "Unsupported file format '.{extension}'. Supported format: .placesmap"
            ));
        }
        let file_name = source_path
            .file_name()
            .ok_or_else(|| "Invalid file name".to_string())?;
        let portable_name = file_name.to_str().ok_or("Import file name must be UTF-8")?;
        self.install_import(portable_name, None, || {
            crate::engine::package::archive::open_file(source_path)
        })
    }

    /// ZIP members may add maps, but a replacement requires an explicit
    /// single-package import. Identical, intact installs remain a no-op.
    pub(super) fn import_zip_member(
        &self,
        name: &str,
        size: u64,
        input: &mut impl Read,
    ) -> Result<ImportedPackage, String> {
        self.install_import(name, Some(size), || Ok(input))
    }

    fn install_import<R: Read>(
        &self,
        portable_name: &str,
        zip_member_size: Option<u64>,
        open: impl FnOnce() -> Result<R, String>,
    ) -> Result<ImportedPackage, String> {
        let _work = crate::engine::perf::workload::span("install_package", 1);
        let _validated = crate::engine::project::ProjectPath::new(portable_name.to_string())?;
        let file_name = std::ffi::OsStr::new(portable_name);
        fs::create_dir_all(&self.levels_dir)
            .map_err(|error| format!("Failed to create levels directory: {error}"))?;
        let target_path = self.levels_dir.join(file_name);
        // One directory-wide OS lock protects stable IDs even when incoming names
        // differ. The kernel releases it on crash; never unlink the lock inode.
        let _installation = InstallationLock::acquire(&self.levels_dir)?;
        for result in fs::read_dir(&self.levels_dir).map_err(|error| error.to_string())? {
            let candidate = result.map_err(|error| error.to_string())?;
            if candidate.file_name() != file_name
                && candidate
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(portable_name))
            {
                return Err(format!(
                    "Import name conflicts with {}; rename the source file",
                    candidate.path().display()
                ));
            }
        }
        // Conflict admission enumerates the current directories under this
        // lock, including earlier publications in the batch. It never uses
        // the UI catalog. Rebuild that catalog once after the entire attempt.
        let (opened, plan) = import_package(
            open()?,
            &target_path,
            zip_member_size,
            |staged_path| {
                let plan = self.accept_import(staged_path, &target_path)?;
                if zip_member_size.is_some()
                    && plan.previous_hash.is_some()
                    && plan.outcome != ImportOutcome::Unchanged
                {
                    return Err("Would replace an installed map. Import this .placesmap on its own to update it.".into());
                }
                Ok(plan)
            },
        )?;
        Ok(ImportedPackage {
            entry: LevelEntry {
                id: opened.level.id,
                name: opened.level.name,
                author: opened.level.author,
                source_type: LevelSourceType::Installed,
                path: plan.target,
                retained_file: None,
            },
            outcome: plan.outcome,
        })
    }

    fn accept_import(&self, staged_path: &Path, named_target: &Path) -> Result<ImportPlan, String> {
        use crate::engine::package::release::{self, UpdateAdmission};
        let _work = crate::engine::perf::workload::span("catalog_conflicts", 1);
        let incoming = release::inspect(staged_path)?;
        let mut matching = Vec::new();
        for (directory, bundled) in [(&self.assets_dir, true), (&self.levels_dir, false)] {
            let paths = match fs::read_dir(directory) {
                Ok(paths) => paths,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.to_string()),
            };
            for item in paths {
                let path = item.map_err(|error| error.to_string())?.path();
                if !crate::engine::package::is_package_path(&path) {
                    continue;
                }
                let Ok(existing) = release::inspect_installed(&path) else {
                    // Unreadable packages cannot be played. A named destination
                    // is still explicitly checked below and never overwritten.
                    continue;
                };
                let same_id = existing
                    .package_id
                    .eq_ignore_ascii_case(&incoming.package_id)
                    && (existing.project
                        || incoming.project
                        || existing.member_ids == incoming.member_ids);
                let overlap = incoming.member_ids.iter().find(|id| {
                    existing
                        .member_ids
                        .iter()
                        .any(|other| other.eq_ignore_ascii_case(id))
                });
                if bundled && (same_id || overlap.is_some()) {
                    return Err(format!(
                        "Map id '{}' belongs to bundled package {}; community imports cannot replace bundled content",
                        overlap.unwrap_or(&incoming.package_id),
                        path.display()
                    ));
                }
                if same_id {
                    matching.push(path);
                } else if let Some(id) = overlap {
                    return Err(format!(
                        "Map id '{id}' is already owned by another package at {}",
                        path.display()
                    ));
                }
            }
        }
        if matching.len() > 1 {
            return Err(format!(
                "Package '{}' has multiple installed copies; resolve the duplicate files before updating",
                incoming.package_id
            ));
        }
        let matched = matching.pop();
        let target = matched.as_deref().unwrap_or(named_target);
        let (previous_hash, outcome) = match fs::symlink_metadata(target) {
            Ok(metadata) => {
                if !metadata.file_type().is_file() {
                    return Err(format!(
                        "Refusing to replace non-regular import destination {}",
                        target.display()
                    ));
                }
                let hash = crate::engine::package::hash::sha256_file(target)?;
                let previous = release::inspect_installed(target).map_err(|error| {
                    format!(
                        "Refusing to replace unreadable map {}: {error}",
                        target.display()
                    )
                })?;
                let outcome = if previous.admit_update(&incoming)? == UpdateAdmission::Unchanged {
                    validate_unchanged_installation(target)?;
                    ImportOutcome::Unchanged
                } else {
                    ImportOutcome::InstalledOrUpdated
                };
                (Some(hash), outcome)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && matched.is_none() => {
                (None, ImportOutcome::InstalledOrUpdated)
            }
            Err(error) => return Err(error.to_string()),
        };
        // A rename update retains the existing filename; never leave a second copy.
        if target != named_target
            && named_target
                .try_exists()
                .map_err(|error| error.to_string())?
        {
            return Err(format!(
                "Incoming filename also names another installed file: {}",
                named_target.display()
            ));
        }
        Ok(ImportPlan {
            target: target.to_path_buf(),
            outcome,
            previous_hash,
        })
    }

    /// Imports every unimported `.placesmap` from `import/` (and the nested
    /// `levels/import/`).
    ///
    /// Raw authoring sources found there are reported with their compiler
    /// command and skipped.
    ///
    /// # Errors
    ///
    /// Returns a message with partial counts when a candidate fails admission.
    pub fn import_available(&mut self) -> Result<ImportCounts, String> {
        let result = self.import_folders();
        // Discover direct drops even if the folders were empty or failed
        // partway through a batch.
        self.refresh();
        result
    }

    fn import_folders(&self) -> Result<ImportCounts, String> {
        fs::create_dir_all(&self.import_dir).map_err(|error| {
            format!(
                "Failed to create import directory {}: {error}",
                self.import_dir.display()
            )
        })?;
        fs::create_dir_all(&self.levels_dir).map_err(|error| {
            format!(
                "Failed to create levels directory {}: {error}",
                self.levels_dir.display()
            )
        })?;
        let mut counts = ImportCounts::default();
        let mut first_error = None;
        let nested_import = self.levels_dir.join("import");
        let candidate_dirs = [self.import_dir.clone(), nested_import];
        for dir in &candidate_dirs {
            let entries = match fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!(
                        "Cannot read import directory {}: {error}",
                        dir.display()
                    ));
                }
            };
            let mut paths: Vec<PathBuf> = entries
                .map(|result| result.map(|entry| entry.path()))
                .collect::<Result<_, _>>()
                .map_err(|error| format!("Cannot enumerate {}: {error}", dir.display()))?;
            paths.sort();
            for path in paths {
                if crate::engine::package::is_package_path(&path) {
                    match self.import_candidate(&path) {
                        Ok(import) => {
                            let count = match import.outcome {
                                ImportOutcome::InstalledOrUpdated => {
                                    &mut counts.installed_or_updated
                                }
                                ImportOutcome::Unchanged => &mut counts.unchanged,
                            };
                            *count = count.saturating_add(1);
                        }
                        Err(error) => {
                            Self::report_skipped_level(&path, &error);
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                } else if path
                    .extension()
                    .is_some_and(|ext| ext == "json" || ext == "zip")
                {
                    crate::engine::logging::warn_once(
                        format!("import-source:{}", path.display()),
                        format!(
                            "[levels] {} is an authoring source; compile it with \
                             `places-editor compile build {}` and import the .placesmap",
                            path.display(),
                            path.display()
                        ),
                    );
                }
            }
        }
        first_error.map_or(Ok(counts), |error| {
            Err(format!("{counts} Skipped a package: {error}"))
        })
    }
}

/// Copies into an exclusively owned sibling and publishes only validated bytes.
struct ImportPlan {
    target: PathBuf,
    outcome: ImportOutcome,
    previous_hash: Option<String>,
}

fn validate_unchanged_installation(path: &Path) -> Result<(), String> {
    // An equal manifest hash is a content claim, not proof that installed
    // payloads remain intact. Never report corrupt installed bytes as a no-op.
    crate::engine::package::world::validate_import(path)
        .map_err(|error| format!("Installed package {} failed integrity validation: {error}; retain it for diagnosis and explicitly remove it before reinstalling", path.display()))
}

fn import_package(
    mut input: impl Read,
    named_target: &Path,
    zip_member_size: Option<u64>,
    accept: impl FnOnce(&Path) -> Result<ImportPlan, String>,
) -> Result<(OpenedPackage, ImportPlan), String> {
    let (temporary, output) = create_temporary(named_target)?;
    let staged = stage_import(&mut input, output, &temporary, zip_member_size)
        .map_err(|error| cleanup_failed_write(&temporary, error))?;
    let plan = accept(&temporary).map_err(|error| cleanup_failed_write(&temporary, error))?;
    drop(input);
    crate::engine::resources::checkpoint()
        .map_err(|error| cleanup_failed_write(&temporary, error))?;
    publish_import(&temporary, &plan)?;
    Ok((staged, plan))
}

fn publish_import(temporary: &Path, plan: &ImportPlan) -> Result<(), String> {
    let publication_error = |error| {
        cleanup_failed_write(
            temporary,
            format!(
                "Failed to publish imported map {}: {error}",
                plan.target.display()
            ),
        )
    };
    if plan.outcome == ImportOutcome::InstalledOrUpdated && plan.previous_hash.is_none() {
        // The directory lock serializes Places imports. The rename also refuses
        // a destination created independently of that lock.
        return crate::engine::package::archive::rename_noreplace(temporary, &plan.target)
            .map_err(publication_error);
    }
    let check_target = || {
        let current_hash = match fs::symlink_metadata(&plan.target) {
            Ok(metadata) if metadata.file_type().is_file() => {
                crate::engine::package::hash::sha256_file(&plan.target)?
            }
            _ => return Err("Import destination changed during admission".into()),
        };
        if plan.previous_hash.as_deref() != Some(current_hash.as_str()) {
            return Err(
                "Import destination changed during admission; previous data retained".into(),
            );
        }
        Ok(())
    };
    let result = if plan.outcome == ImportOutcome::Unchanged {
        check_target().and_then(|()| fs::remove_file(temporary).map_err(|error| error.to_string()))
    } else {
        crate::engine::package::archive::publish_package(temporary, &plan.target, check_target)
    };
    result.map_err(|error| cleanup_failed_write(temporary, error))
}

/// Owns and closes the write handle before validation or temporary cleanup.
fn stage_import(
    input: &mut impl Read,
    mut output: fs::File,
    temporary: &Path,
    zip_member_size: Option<u64>,
) -> Result<OpenedPackage, String> {
    let _work = crate::engine::perf::workload::span("stage_package", 1);
    let copied = std::io::copy(
        &mut input.take(MAX_IMPORT_BYTES.saturating_add(1)),
        &mut output,
    )
    .map_err(|error| {
        format!(
            "Failed to stage imported map {}: {error}",
            temporary.display()
        )
    })?;
    if let Some(expected) = zip_member_size
        && copied != expected
    {
        return Err(format!(
            "ZIP member declares {expected} bytes but decoded {copied} bytes"
        ));
    }
    if copied > MAX_IMPORT_BYTES {
        return Err(format!(
            "Import source grew beyond the byte limit ({MAX_IMPORT_BYTES})"
        ));
    }
    output.flush().map_err(|error| {
        format!(
            "Failed to flush imported map {}: {error}",
            temporary.display()
        )
    })?;
    output.sync_all().map_err(|error| {
        format!(
            "Failed to sync imported map {}: {error}",
            temporary.display()
        )
    })?;
    drop(output);
    crate::engine::package::world::validate_import(temporary)?;
    crate::engine::package::world::open(temporary)
        .map_err(|error| format!("Imported map validation failed: {error}"))
}

/// Serializes admission through publication across threads and processes.
struct InstallationLock(fs::File);
impl InstallationLock {
    fn acquire(directory: &Path) -> Result<Self, String> {
        let path = directory.join(".places-import.lock");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| {
                format!(
                    "Cannot open package installation lock {}: {error}",
                    path.display()
                )
            })?;
        if !file
            .metadata()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            return Err("Package installation lock is not a regular file".into());
        }
        // Fail promptly instead of blocking the menu behind another process.
        file.try_lock().map_err(|error| format!("Another package import is active, or the installation lock is unavailable: {error}. Retry after it finishes."))?;
        Ok(Self(file))
    }
}
impl Drop for InstallationLock {
    fn drop(&mut self) {
        // Closing also releases the OS lock, including during unwinding/crash.
        let _released = self.0.unlock();
    }
}
