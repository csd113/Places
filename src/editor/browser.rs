//! Shared catalog search and asynchronous preview scheduling. The cache keeps
//! at most one full visible page, with nearby entries using spare capacity.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    App,
    actions::Popup,
    actions::gameplay::GameplayChoice,
    ui::{
        Action,
        dock::{Catalog, Tab},
    },
};
use crate::engine::{assets::AssetType, materials::RawImage, render::UiImage};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChoiceKind {
    Models,
    Materials,
    Glass,
    Emissions,
    Trims,
    Fixtures,
    Entities,
    CharacterTextures,
    Skies,
}

impl ChoiceKind {
    fn accepts(self, asset_type: &str) -> bool {
        match self {
            Self::Models => matches!(asset_type, AssetType::PROP | AssetType::ENTITY),
            Self::Emissions => matches!(asset_type, AssetType::MATERIAL | AssetType::LIGHT),
            Self::Materials | Self::Trims | Self::Glass => asset_type == AssetType::MATERIAL,
            Self::Fixtures => asset_type == AssetType::LIGHT,
            Self::Entities => asset_type == AssetType::ENTITY,
            Self::Skies | Self::CharacterTextures => asset_type == AssetType::TEXTURE,
        }
    }
}

/// Only file-backed texture entries classified for entities can be fitted
/// character sheets. The worker checks actual dimensions and opacity too.
pub(super) fn character_sheet<'a>(
    catalog: &'a crate::engine::assets::AssetCatalog,
    id: &str,
) -> Option<&'a str> {
    let entry = catalog.get(id)?;
    if entry.asset_class.as_str() != crate::engine::assets::AssetClass::ENTITY
        || entry.surface.as_deref() == Some("sky")
    {
        return None;
    }
    catalog.texture_path(id)
}

struct SearchEntry {
    id: String,
    asset_type: AssetType,
    theme: String,
    text: String,
    trim: bool,
    texture_role: Option<ChoiceKind>,
    glass: bool,
}

struct Choices {
    kind: ChoiceKind,
    theme: usize,
    query: String,
    ids: Rc<[String]>,
}

pub(super) const DOOR_PREVIEWS: [&str; 7] = [
    "editor:door_interior",
    "editor:door_sauna",
    "editor:door_restroom",
    "core:hollow_metal_exit_door_single",
    "core:hollow_metal_exit_door_double",
    "mall:security_shutter",
    "laboratory:chamber_door",
];

pub(super) const PAGE_SIZE: usize = 24;

#[derive(Clone, Copy, Default)]
pub(super) enum RoomSurface {
    #[default]
    Surface,
    Ceiling,
}

impl RoomSurface {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Surface => Self::Ceiling,
            Self::Ceiling => Self::Surface,
        }
    }
}

/// A search belongs to one surface. Opening a picker must leave the dock
/// exactly where the author left it, including its visible query and page.
#[derive(Default)]
pub(super) struct Filter {
    pub query: String,
    pub theme: usize,
    choices: RefCell<Option<Choices>>,
}

#[derive(Default)]
pub(super) struct Browser {
    pub compact: bool,
    pub picker: Filter,
    pub room_surface: RoomSurface,
    pub popup_choice: Option<String>,
    dock_choices: [Option<String>; 4],
    themes: Vec<String>,
    // Owned by this immutable catalog's browser. Replacing/reloading the catalog
    // constructs a new browser, including its search index and image cache.
    search: Vec<SearchEntry>,
    tiles: Arc<Tiles>,
    request: Vec<String>,
    visible: usize,
    job: Option<PreviewJob>,
    refresh: bool,
}

impl Browser {
    pub fn dock_choice(&self, catalog: Catalog) -> Option<&str> {
        self.dock_choices.get(catalog.index())?.as_deref()
    }

    pub fn choose_dock(&mut self, catalog: Catalog, id: String) {
        if let Some(choice) = self.dock_choices.get_mut(catalog.index()) {
            *choice = Some(id);
        }
    }

    pub fn reset_picker(&mut self) {
        self.picker = Filter::default();
        self.popup_choice = None;
    }

    pub fn choices(&self, kind: ChoiceKind) -> Rc<[String]> {
        self.filtered(kind, &self.picker)
    }

    fn filtered(&self, kind: ChoiceKind, filter: &Filter) -> Rc<[String]> {
        if let Some(cached) = &*filter.choices.borrow()
            && cached.kind == kind
            && cached.theme == filter.theme
            && cached.query == filter.query
        {
            return Rc::clone(&cached.ids);
        }
        let query = filter.query.to_lowercase();
        let theme = self.themes.get(filter.theme);
        let ids: Rc<[String]> = self
            .entries(kind)
            .filter(|entry| filter.theme == 0 || theme == Some(&entry.theme))
            .filter(|entry| {
                query
                    .split_whitespace()
                    .all(|term| entry.text.contains(term))
            })
            .map(|entry| entry.id.clone())
            .collect();
        *filter.choices.borrow_mut() = Some(Choices {
            kind,
            theme: filter.theme,
            query: filter.query.clone(),
            ids: Rc::clone(&ids),
        });
        ids
    }

    fn entries(&self, kind: ChoiceKind) -> impl Iterator<Item = &SearchEntry> {
        self.search
            .iter()
            .filter(move |entry| kind.accepts(entry.asset_type.as_str()))
            .filter(move |entry| kind != ChoiceKind::Trims || entry.trim)
            .filter(move |entry| {
                !matches!(kind, ChoiceKind::Skies | ChoiceKind::CharacterTextures)
                    || entry.texture_role == Some(kind)
            })
            .filter(move |entry| kind != ChoiceKind::Glass || entry.glass)
    }

    /// A component draft owns its own filter without changing the dock's query.
    pub fn searchable(&self, kind: ChoiceKind) -> impl Iterator<Item = (&str, &str)> {
        self.entries(kind)
            .map(|entry| (entry.id.as_str(), entry.text.as_str()))
    }
    pub fn new(catalog: &crate::engine::assets::AssetCatalog) -> Self {
        let mut themes = vec!["All themes".into()];
        let unique = catalog
            .entries()
            .into_iter()
            .map(|e| {
                e.theme
                    .as_ref()
                    .map_or("Shared", |t| t.as_str())
                    .to_string()
            })
            .collect::<std::collections::BTreeSet<_>>();
        themes.extend(unique);
        let trims = catalog
            .trim_materials()
            .into_iter()
            .map(|entry| entry.id.clone())
            .collect::<std::collections::BTreeSet<_>>();
        Self {
            compact: true,
            picker: Filter::default(),
            room_surface: RoomSurface::default(),
            popup_choice: None,
            dock_choices: [const { None }; 4],
            themes,
            search: catalog
                .entries()
                .into_iter()
                .map(|entry| SearchEntry {
                    id: entry.id.clone(),
                    trim: trims.contains(&entry.id),
                    texture_role: if entry.surface.as_deref() == Some("sky") {
                        Some(ChoiceKind::Skies)
                    } else {
                        character_sheet(catalog, &entry.id).map(|_| ChoiceKind::CharacterTextures)
                    },
                    glass: entry.alpha_mode.as_deref() == Some("blend"),
                    asset_type: entry.asset_type.clone(),
                    theme: entry
                        .theme
                        .as_ref()
                        .map_or("Shared", |theme| theme.as_str())
                        .to_owned(),
                    text: search_text(catalog, entry),
                })
                .collect(),
            tiles: Arc::default(),
            request: Vec::new(),
            visible: 0,
            job: None,
            refresh: false,
        }
    }

    pub fn cached_tiles(&self) -> usize {
        self.tiles.len()
    }

    pub fn image(&self, id: &str) -> Option<&Arc<RawImage>> {
        Some(&self.tiles.get(id)?.as_ref().ok()?.image)
    }

    pub fn verified_sheet(&self, id: &str) -> bool {
        !self.refresh
            && !self.pending()
            && self
                .tiles
                .get(id)
                .is_some_and(|result| result.as_ref().is_ok_and(|tile| tile.digest.is_none()))
    }

    pub fn feedback(&self, id: &str) -> &str {
        match self.tiles.get(id) {
            Some(Ok(_)) => "",
            Some(Err(_)) => "Preview unavailable",
            None => "Loading preview...",
        }
    }

    pub const fn pending(&self) -> bool {
        self.job.is_some()
    }

    pub fn recheck_previews(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Release);
        }
        self.refresh = true;
    }

    fn suspend(&mut self) {
        if self.request.is_empty() && !self.pending() {
            return;
        }
        self.recheck_previews();
        self.request.clear();
        self.visible = 0;
        let _retired = self.finish_page(false);
    }

    /// Only the newest visible page is queued while a superseded worker exits.
    /// An idle draw does no file I/O, image decode or catalog traversal.
    pub fn request_page(&mut self, ids: &[String], page: usize, size: usize) -> bool {
        self.request_tiles(ids, page, size, None)
    }

    fn request_tiles(
        &mut self,
        ids: &[String],
        page: usize,
        size: usize,
        sheets: Option<&crate::engine::assets::AssetCatalog>,
    ) -> bool {
        let start = page.saturating_mul(size);
        let tail = ids.get(start..).unwrap_or_default();
        let visible = tail.len().min(size).min(PAGE_SIZE);
        let capacity = if visible == 0 {
            0
        } else {
            PAGE_SIZE.min(visible.saturating_add(4))
        };
        let nearby = tail
            .iter()
            .chain(ids.iter().take(start).rev())
            .take(capacity);
        if visible != self.visible || !nearby.clone().eq(self.request.iter()) {
            self.recheck_previews();
            self.visible = visible;
            self.request.clear();
            self.request.extend(nearby.cloned());
        }
        let changed = self.finish_page(false);
        if self.refresh && self.job.is_none() && self.visible > 0 {
            self.refresh = false;
            match PreviewJob::start(self.request.clone(), Arc::clone(&self.tiles), sheets) {
                Ok(job) => self.job = Some(job),
                Err(error) => {
                    self.failed_page(&error);
                    return true;
                }
            }
        }
        changed
    }

    fn failed_page(&mut self, error: &str) {
        self.tiles = Arc::new(
            self.request
                .iter()
                .map(|id| (id.clone(), Err(error.to_owned())))
                .collect(),
        );
    }

    /// The explicit CPU diagnostic waits for the same worker. Native paints
    /// only retire workers that have already finished.
    pub fn finish_page(&mut self, wait: bool) -> bool {
        if !wait
            && self
                .job
                .as_ref()
                .is_none_or(|job| !job.worker.is_finished())
        {
            return false;
        }
        let Some(job) = self.job.take() else {
            return false;
        };
        let result = job.worker.join();
        if job.cancel.load(Ordering::Acquire) {
            return false;
        }
        match result {
            Ok(Ok(loaded)) => self.tiles = Arc::new(loaded),
            Ok(Err(error)) => self.failed_page(&error),
            Err(_) => self.failed_page("Preview worker stopped"),
        }
        true
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.recheck_previews();
        let _retired = self.finish_page(true);
    }
}

fn search_text(
    catalog: &crate::engine::assets::AssetCatalog,
    entry: &crate::engine::assets::AssetEntry,
) -> String {
    let theme = entry.theme.as_ref().map_or("Shared", |t| t.as_str());
    let theme_name = catalog
        .themes()
        .iter()
        .find(|item| item.id.as_str() == theme)
        .map_or("", |item| item.display_name.as_str());
    format!(
        "{} {} {} {theme} {theme_name} {} {}",
        entry.id,
        entry.display_name,
        entry.asset_type.as_str(),
        entry.category.as_deref().unwrap_or_default(),
        entry.surface.as_deref().unwrap_or_default(),
    )
    .to_lowercase()
}

struct Cached {
    digest: Option<String>,
    image: Arc<RawImage>,
}

type Tiles = BTreeMap<String, Result<Cached, String>>;

struct PreviewJob {
    worker: std::thread::JoinHandle<Result<Tiles, String>>,
    cancel: Arc<AtomicBool>,
}

impl PreviewJob {
    fn start(
        ids: Vec<String>,
        previous: Arc<Tiles>,
        sheets: Option<&crate::engine::assets::AssetCatalog>,
    ) -> Result<Self, String> {
        let sheet_paths = sheets.map(|catalog| {
            ids.iter()
                .map(|id| character_sheet(catalog, id).map(str::to_owned))
                .collect::<Vec<_>>()
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        let worker = std::thread::Builder::new()
            .name("editor-catalog-previews".to_owned())
            .spawn(move || {
                let root = crate::engine::paths::assets()?
                    .canonicalize()
                    .map_err(|e| e.to_string())?;
                if let Some(paths) = sheet_paths {
                    let mut tiles = Tiles::new();
                    for (id, path) in ids.into_iter().zip(paths) {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let image = load_sheet(&root, path.as_deref(), &id);
                        let _previous = tiles.insert(id, image);
                    }
                    return Ok(tiles);
                }
                let index_path = root
                    .join("editor/previews.json")
                    .canonicalize()
                    .map_err(|error| error.to_string())?;
                if !index_path.starts_with(&root) {
                    return Err("Preview index is outside installed assets".into());
                }
                let metadata = crate::engine::assets::read_asset_bytes(&index_path, 1_048_576)
                    .map_err(|e| e.to_string())?;
                let index: serde_json::Value =
                    serde_json::from_slice(&metadata).map_err(|e| e.to_string())?;
                let mut tiles = Tiles::new();
                for id in ids {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let old = previous.get(&id).and_then(|tile| tile.as_ref().ok());
                    let image = load_tile(&root, index.get(&id), old);
                    let _previous = tiles.insert(id, image);
                }
                Ok(tiles)
            })
            .map_err(|error| format!("Cannot start catalog previews: {error}"))?;
        Ok(Self { worker, cancel })
    }
}

fn load_sheet(root: &std::path::Path, installed: Option<&str>, id: &str) -> Result<Cached, String> {
    let path = installed.ok_or("Character texture is no longer installed")?;
    let sheet = crate::engine::props::load_character_texture(root, path, id)?;
    Ok(Cached {
        digest: None,
        image: Arc::new(crate::engine::materials::color::resize_color(
            &sheet, 120, 120,
        )),
    })
}

fn load_tile(
    root: &std::path::Path,
    entry: Option<&serde_json::Value>,
    previous: Option<&Cached>,
) -> Result<Cached, String> {
    let relative = entry
        .and_then(|value| value.get("path"))
        .and_then(serde_json::Value::as_str)
        .ok_or("No committed preview for this asset")?;
    if !(relative.starts_with("editor/previews/")
        || relative.starts_with("editor/native-previews/"))
        || !std::path::Path::new(relative)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("webp"))
        || relative.contains(['\\', ':'])
        || relative
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err("Invalid catalog preview path".into());
    }
    let path = root
        .join(relative)
        .canonicalize()
        .map_err(|error| error.to_string())?;
    if !path.starts_with(root) {
        return Err("Preview is outside the installed assets".into());
    }
    let bytes = crate::engine::assets::read_asset_bytes(
        &path,
        crate::engine::materials::MAX_ENCODED_IMAGE_BYTES,
    )
    .map_err(|error| error.to_string())?;
    // The index also records source-model identities. Reuse depends on the
    // actual installed thumbnail bytes, including a replaced file at the same path.
    let digest = crate::engine::package::hash::sha256_hex(&bytes);
    let image =
        if let Some(cached) = previous.filter(|cached| cached.digest.as_ref() == Some(&digest)) {
            Arc::clone(&cached.image)
        } else {
            let decoded = crate::engine::materials::decode_image(&bytes)?;
            if decoded.width != 160 || decoded.height != 120 {
                return Err("Invalid catalog preview dimensions".into());
            }
            Arc::new(decoded)
        };
    Ok(Cached {
        digest: Some(digest),
        image,
    })
}
pub(super) struct Tile {
    pub bounds: [f32; 4],
    pub image: [f32; 4],
    pub caption: [f32; 4],
}

impl Tile {
    fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        // Keep the original target and paging geometry. Reserve a second
        // caption line where a useful 4:3 preview still fits above it.
        let extra = if height >= 25.0 { 8.0 } else { 0.0 };
        let image_height = height - extra;
        let image_width = image_height * (4.0 / 3.0);
        Self {
            bounds: [x, y, width, height + 11.0],
            image: [
                (width - image_width).mul_add(0.5, x),
                y + 1.0,
                image_width,
                image_height,
            ],
            caption: [x + 2.0, y + image_height + 3.0, width - 4.0, 7.0 + extra],
        }
    }
}

pub(super) fn tile_bounds(offset: usize, compact: bool) -> Tile {
    let (columns, stride, row_stride, height) = if compact {
        (6, 57.0, 34.0, 21.0)
    } else {
        (5, 69.0, 46.0, 33.0)
    };
    let col = f32::from(u16::try_from(offset.checked_rem(columns).unwrap_or(0)).unwrap_or(0));
    let row = f32::from(u16::try_from(offset.checked_div(columns).unwrap_or(0)).unwrap_or(0));
    Tile::new(
        col.mul_add(stride, 123.0),
        row.mul_add(row_stride, 75.0),
        stride - 4.0,
        height,
    )
}

#[derive(Clone, Copy)]
pub(super) struct DockLayout {
    pub top: f32,
    pub compact: bool,
}

impl DockLayout {
    pub const fn row(y: f32) -> [f32; 4] {
        [5.0, y, 94.0, 11.0]
    }

    pub const fn pair(y: f32, right: bool) -> [f32; 4] {
        [if right { 54.0 } else { 5.0 }, y, 45.0, 11.0]
    }

    pub fn tile(self, offset: usize) -> Tile {
        let top = self.top + 26.0;
        // The free escalator draft leaves space for just one paired row.
        if self.compact && top + 38.0 > 222.0 {
            let [x, y, width, _] = Self::pair(top, offset % 2 == 1);
            return Tile::new(x, y, width, 210.0 - top);
        }
        // The same row bounds drive drawing, thumbnail placement and hits.
        // Four rows fit above the asset details; Build keeps two rows.
        let row = f32::from(u16::try_from(offset).unwrap_or(0));
        let y = row.mul_add(20.0, top);
        Tile {
            bounds: [5.0, y, 94.0, 18.0],
            image: [7.0, y + 1.5, 20.0, 15.0],
            caption: [29.0, y + 1.5, 68.0, 15.0],
        }
    }

    pub const fn filter(self) -> [f32; 4] {
        [
            5.0,
            self.top + 13.0,
            if self.inline_pager() { 38.0 } else { 94.0 },
            11.0,
        ]
    }

    // The free escalator draft needs the extra row for its own controls.
    pub const fn inline_pager(self) -> bool {
        self.compact && self.top > 144.0
    }

    pub const fn pager(self) -> [[f32; 4]; 3] {
        if self.inline_pager() {
            [
                [45.0, self.top + 13.0, 11.0, 11.0],
                [57.0, self.top + 13.0, 30.0, 11.0],
                [88.0, self.top + 13.0, 11.0, 11.0],
            ]
        } else {
            let y = if self.compact { 209.0 } else { 223.0 };
            [
                [5.0, y, 24.0, 11.0],
                [31.0, y, 42.0, 11.0],
                [75.0, y, 24.0, 11.0],
            ]
        }
    }

    const fn bounds(self) -> [f32; 4] {
        [
            5.0,
            self.top,
            94.0,
            (if self.compact { 235.0 } else { 234.0 }) - self.top,
        ]
    }
}

pub(super) fn trim_tile_bounds(offset: usize) -> [f32; 4] {
    let index = offset.min(super::authoring::TRIM_FINISH_PAGE_SIZE.saturating_sub(1));
    let row = f32::from(u16::try_from(index).unwrap_or(0));
    [123.0, row.mul_add(33.0, 75.0), 40.0, 30.0]
}

impl App {
    pub(super) const fn dock_layout(&self) -> DockLayout {
        let compact = matches!(self.dock.tab, Tab::Build);
        let top = if compact {
            super::tools::escalators::options_bottom(self) + 3.0
        } else {
            72.0
        };
        DockLayout { top, compact }
    }

    pub(super) const fn dock_page_size(&self) -> usize {
        match self.dock.tab {
            Tab::Build => 2,
            Tab::Assets | Tab::Lighting => 4,
        }
    }

    pub(super) const fn browser_page_size(&self) -> usize {
        if matches!(self.popup, Some(Popup::TrimFinish { draft: _, page: _ })) {
            super::authoring::TRIM_FINISH_PAGE_SIZE
        } else if self.popup.is_none() {
            self.dock_page_size()
        } else if self.browser.compact {
            24
        } else {
            15
        }
    }

    pub(super) fn dock_choices(&self) -> Rc<[String]> {
        match self.dock.catalog {
            Catalog::Materials => self
                .browser
                .filtered(ChoiceKind::Materials, &self.dock.filter),
            Catalog::Models => self.browser.filtered(ChoiceKind::Models, &self.dock.filter),
            Catalog::Fixtures => self
                .browser
                .filtered(ChoiceKind::Fixtures, &self.dock.filter),
            Catalog::Doors => self.matching_doors(&self.dock.filter.query),
        }
    }

    pub(super) fn trim_choices(&self) -> Rc<[String]> {
        if let Some(Popup::TrimFinish { draft, page: _ }) = &self.popup {
            super::authoring::catalog_choices(self, draft)
        } else {
            self.browser.choices(ChoiceKind::Trims)
        }
    }
    pub(super) fn browser_page(&self) -> Option<(Rc<[String]>, usize)> {
        match self.popup {
            Some(Popup::DoorAssets) => Some((self.door_choices(), 0)),
            Some(Popup::Physical(ref draft)) => draft.browser_page(self),
            Some(Popup::TrimFinish { page, draft: _ }) => Some((self.trim_choices(), page)),
            Some(Popup::Library {
                materials,
                page,
                wall_side: _,
            }) => Some((self.library(materials), page)),
            Some(Popup::GameplayChoices {
                choice:
                    choice @ (GameplayChoice::EntityModel
                    | GameplayChoice::NewEntity
                    | GameplayChoice::NewSpawn
                    | GameplayChoice::Fixture),
                page,
            }) => Some((self.gameplay_choices(choice), page)),
            None if self.navigation.visible => None,
            None if !self.navigation.visible => Some((self.dock_choices(), self.dock.page)),
            _ => None,
        }
    }

    pub(super) fn door_choices(&self) -> Rc<[String]> {
        self.matching_doors(&self.browser.picker.query)
    }

    fn matching_doors(&self, query: &str) -> Rc<[String]> {
        let terms = query.to_lowercase();
        DOOR_PREVIEWS
            .into_iter()
            .filter(|id| id.starts_with("editor:") || self.catalog.placeable(id).is_some())
            .filter(|id| {
                let text = format!("{} {}", id, door_name(id)).to_lowercase();
                terms.split_whitespace().all(|term| text.contains(term))
            })
            .map(str::to_owned)
            .collect()
    }

    pub(super) const fn catalog_filter(&self) -> &Filter {
        if self.popup.is_some() {
            &self.browser.picker
        } else {
            &self.dock.filter
        }
    }

    const fn catalog_filter_mut(&mut self) -> &mut Filter {
        if self.popup.is_some() {
            &mut self.browser.picker
        } else {
            &mut self.dock.filter
        }
    }

    pub(super) fn browser_theme_label(&self) -> &str {
        self.theme_name(self.catalog_filter().theme)
    }

    pub(super) fn theme_name(&self, index: usize) -> &str {
        let Some(id) = self.browser.themes.get(index) else {
            return "All themes";
        };
        self.catalog
            .themes()
            .iter()
            .find(|theme| theme.id.as_str() == id)
            .map_or(id.as_str(), |theme| theme.display_name.as_str())
    }

    pub(super) fn browser_images(&mut self) -> Vec<UiImage> {
        if matches!(self.popup, Some(super::Popup::PropHunt(_))) {
            return self.prop_hunt_images();
        }
        if self.runtime_active()
            || self.runtime_preparing()
            || (self.navigation.visible && self.popup.is_none())
            || self.document.is_none()
        {
            self.browser.suspend();
            return Vec::new();
        }
        let Some((ids, page)) = self.browser_page() else {
            self.browser.suspend();
            return Vec::new();
        };
        let remaining = ids
            .get(page.saturating_mul(self.browser_page_size())..)
            .unwrap_or_default();
        let (visible, _) = remaining.split_at(remaining.len().min(self.browser_page_size()));
        let skins = matches!(&self.popup, Some(Popup::Physical(draft)) if draft.browsing_skins());
        let size = self.browser_page_size();
        let changed = if skins {
            self.browser
                .request_tiles(&ids, page, size, Some(&self.catalog))
        } else {
            self.browser.request_page(&ids, page, size)
        };
        if changed {
            self.invalidate_chrome();
        }
        let modal = self.popup.is_some();
        let trim_picker = matches!(self.popup, Some(Popup::TrimFinish { draft: _, page: _ }));
        visible
            .iter()
            .enumerate()
            .filter_map(|(index, id)| {
                let bounds = if trim_picker {
                    trim_tile_bounds(index)
                } else if skins {
                    if !self.browser.verified_sheet(id) {
                        return None;
                    }
                    let [x, y, width, height] = tile_bounds(index, self.browser.compact).image;
                    [(width - height).mul_add(0.5, x), y, height, height]
                } else if modal {
                    tile_bounds(index, self.browser.compact).image
                } else {
                    self.dock_layout().tile(index).image
                };
                Some(UiImage {
                    bounds: self.viewport.layout().rect(bounds, modal),
                    image: Arc::clone(self.browser.image(id)?),
                })
            })
            .collect()
    }

    pub(super) fn browser_theme(&mut self) {
        self.catalog_filter_mut().theme = self
            .catalog_filter()
            .theme
            .saturating_add(1)
            .checked_rem(self.browser.themes.len().max(1))
            .unwrap_or(0);
        self.reset_browser_page();
    }

    pub(super) const fn reset_browser_page(&mut self) {
        if let Some(
            Popup::Library {
                page,
                materials: _,
                wall_side: _,
            }
            | Popup::GameplayChoices { page, choice: _ }
            | Popup::TrimFinish { page, draft: _ },
        ) = &mut self.popup
        {
            *page = 0;
        } else if let Some(Popup::Physical(draft)) = &mut self.popup {
            draft.reset_browser_page();
        } else if self.popup.is_none() {
            self.dock.page = 0;
        }
        // Search edits and paging preserve the identity of the focused control.
    }

    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "Filter irrelevant SDL events before constructing the current catalog page."
    )]
    pub(super) fn browser_event(
        &mut self,
        event: &sdl3::event::Event,
        window: &sdl3::video::Window,
    ) -> bool {
        use sdl3::{event::Event, keyboard::Keycode};
        if !matches!(
            event,
            Event::KeyDown { .. } | Event::TextInput { .. } | Event::MouseWheel { .. }
        ) || self.runtime_active()
            || self.runtime_preparing()
            || self.browser_page().is_none()
        {
            return false;
        }
        let search_focused =
            self.dock.search && self.focused_action() == Some(Action::BrowserSearch);
        if (search_focused && self.browser_search_event(event)) || self.browser_wheel(event, window)
        {
            return true;
        }
        let catalog_focused = matches!(
            self.focused_action(),
            Some(
                Action::BrowserSearch
                    | Action::BrowserTheme
                    | Action::ThumbnailSize
                    | Action::MaterialTarget
                    | Action::ChooseAsset(_)
                    | Action::TrimFinish(_)
                    | Action::Physical(super::tools::physical::Command::Choose(_))
                    | Action::GameChoose(_, _)
                    | Action::DockChoose(_)
                    | Action::Asset(_)
                    | Action::Page(_)
            )
        );
        if let Event::KeyDown {
            keycode: Some(key),
            timestamp: _,
            window_id: _,
            scancode: _,
            keymod: _,
            repeat: _,
            which: _,
            raw: _,
        } = event
        {
            if catalog_focused && matches!(key, Keycode::Left | Keycode::Right) {
                self.page_library(*key == Keycode::Right);
                return true;
            }
            // Printable shortcuts stay with the focused field; Tab and Escape
            // retain their ordinary focus/dismissal route.
            if search_focused && !matches!(key, Keycode::Tab | Keycode::Escape) {
                return true;
            }
        }
        false
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "A focused catalog search owns only text and its editing keys; unrelated SDL events retain their existing handlers."
    )]
    fn browser_search_event(&mut self, event: &sdl3::event::Event) -> bool {
        use sdl3::{event::Event, keyboard::Keycode};
        match event {
            Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } => {
                if self.catalog_filter().query.len().saturating_add(text.len()) <= 96 {
                    self.catalog_filter_mut().query.push_str(text);
                }
            }
            Event::KeyDown {
                keycode: Some(key),
                keymod,
                timestamp: _,
                window_id: _,
                scancode: _,
                repeat,
                which: _,
                raw: _,
            } => {
                if *key == Keycode::A && super::input::command(*keymod) {
                    self.catalog_filter_mut().query.clear();
                } else if *key == Keycode::Backspace {
                    let _removed = self.catalog_filter_mut().query.pop();
                } else if *key == Keycode::Escape && self.popup.is_none() && !repeat {
                    self.catalog_filter_mut().query.clear();
                    self.dock.search = false;
                } else if *key == Keycode::Return && !repeat {
                    self.dock.search = false;
                    return true;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
        self.reset_browser_page();
        true
    }

    fn browser_wheel(&mut self, event: &sdl3::event::Event, window: &sdl3::video::Window) -> bool {
        use sdl3::{event::Event, mouse::MouseWheelDirection};
        let Event::MouseWheel {
            y,
            timestamp: _,
            window_id: _,
            which: _,
            x: _,
            direction,
            mouse_x,
            mouse_y,
            integer_x: _,
            integer_y: _,
        } = event
        else {
            return false;
        };
        let over_catalog =
            super::input::ui_point(window, [*mouse_x, *mouse_y]).is_some_and(|point| {
                if self.popup.is_none() {
                    let [left, upper, width, height] = self
                        .viewport
                        .layout()
                        .rect(self.dock_layout().bounds(), false);
                    self.viewport.layout().left_dock(point)
                        && point[0] >= left
                        && point[0] < left + width
                        && point[1] >= upper
                        && point[1] < upper + height
                } else {
                    let [left, top, width, height] = self
                        .viewport
                        .layout()
                        .rect([116.0, 43.0, 354.0, 197.0], true);
                    point[0] >= left
                        && point[0] < left + width
                        && point[1] >= top
                        && point[1] < top + height
                }
            });
        if over_catalog && *y != 0.0 {
            self.page_library(if *direction == MouseWheelDirection::Flipped {
                *y > 0.0
            } else {
                *y < 0.0
            });
        }
        over_catalog
    }
}

pub(super) const fn choice_action(choice: Option<GameplayChoice>, index: usize) -> Action {
    match choice {
        None | Some(GameplayChoice::Fixture) => Action::ChooseAsset(index),
        Some(c) => Action::GameChoose(c, index),
    }
}

pub(super) fn door_name(id: &str) -> &str {
    match id {
        "editor:door_interior" => "Interior door",
        "editor:door_sauna" => "Sauna door",
        "editor:door_restroom" => "Restroom door",
        "core:hollow_metal_exit_door_single" => "Hollow-metal exit door",
        "core:hollow_metal_exit_door_double" => "Hollow-metal exit door pair",
        "mall:security_shutter" => "Security shutter",
        "laboratory:chamber_door" => "Motorized chamber door",
        _ => id,
    }
}
