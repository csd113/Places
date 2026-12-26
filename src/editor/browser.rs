//! Committed catalog artwork, decoded one visible tile per frame, never baked
//! or rendered continuously. Twenty-four 160x120 tiles cost at most 1.76 MiB.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use super::{
    App,
    actions::Popup,
    gameplay_actions::GameplayChoice,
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
    Trims,
    Fixtures,
    Entities,
}

impl ChoiceKind {
    fn accepts(self, asset_type: &str) -> bool {
        match self {
            Self::Models => matches!(asset_type, AssetType::PROP | AssetType::ENTITY),
            Self::Materials | Self::Trims => asset_type == AssetType::MATERIAL,
            Self::Fixtures => asset_type == AssetType::LIGHT,
            Self::Entities => asset_type == AssetType::ENTITY,
        }
    }
}

struct SearchEntry {
    id: String,
    asset_type: AssetType,
    theme: String,
    text: String,
    trim: bool,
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

#[derive(Default)]
pub(super) struct Browser {
    pub compact: bool,
    pub query: String,
    pub room_surface: RoomSurface,
    pub theme: usize,
    pub popup_choice: Option<String>,
    dock_choices: [Option<String>; 4],
    themes: Vec<String>,
    // Owned by this immutable catalog's browser. Replacing/reloading the catalog
    // constructs a new browser, including its search index and image cache.
    search: Vec<SearchEntry>,
    choices: RefCell<Option<Choices>>,
    index: Option<serde_json::Value>,
    tiles: BTreeMap<String, Result<Arc<RawImage>, String>>,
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

    pub fn choices(&self, kind: ChoiceKind) -> Rc<[String]> {
        if let Some(cached) = &*self.choices.borrow()
            && cached.kind == kind
            && cached.theme == self.theme
            && cached.query == self.query
        {
            return Rc::clone(&cached.ids);
        }
        let query = self.query.to_lowercase();
        let theme = self.themes.get(self.theme);
        let unfiltered = kind == ChoiceKind::Trims;
        let ids: Rc<[String]> = self
            .search
            .iter()
            .filter(|entry| kind.accepts(entry.asset_type.as_str()))
            .filter(|entry| kind != ChoiceKind::Trims || entry.trim)
            .filter(|entry| unfiltered || self.theme == 0 || theme == Some(&entry.theme))
            .filter(|entry| unfiltered || entry.text.contains(&query))
            .map(|entry| entry.id.clone())
            .collect();
        *self.choices.borrow_mut() = Some(Choices {
            kind,
            theme: self.theme,
            query: self.query.clone(),
            ids: Rc::clone(&ids),
        });
        ids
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
            themes,
            search: catalog
                .entries()
                .into_iter()
                .map(|entry| SearchEntry {
                    id: entry.id.clone(),
                    trim: trims.contains(&entry.id),
                    asset_type: entry.asset_type.clone(),
                    theme: entry
                        .theme
                        .as_ref()
                        .map_or("Shared", |theme| theme.as_str())
                        .to_owned(),
                    text: format!("{} {}", entry.id, entry.display_name).to_lowercase(),
                })
                .collect(),
            ..Self::default()
        }
    }

    pub const fn cached_tiles(&self) -> usize {
        self.tiles.len()
    }

    pub fn image(&self, id: &str) -> Option<&Arc<RawImage>> {
        self.tiles.get(id)?.as_ref().ok()
    }

    pub fn feedback(&self, id: &str) -> &str {
        match self.tiles.get(id) {
            Some(Ok(_)) => "",
            Some(Err(_)) => "Preview unavailable",
            None => "Loading preview...",
        }
    }

    pub(super) fn prepare_one(&mut self, visible: &[String]) {
        if self.tiles.len() >= 24 {
            self.tiles.retain(|id, _| visible.contains(id));
        }
        let Some(id) = visible.iter().find(|id| !self.tiles.contains_key(*id)) else {
            return;
        };
        let loaded = crate::engine::paths::assets().and_then(|root| {
            if self.index.is_none() {
                let bytes = crate::engine::project::read_bounded_file(
                    &root.join("editor/previews.json"),
                    1_048_576,
                )?;
                self.index = Some(serde_json::from_slice(&bytes).map_err(|e| e.to_string())?);
            }
            let path = self
                .index
                .as_ref()
                .and_then(|v| v.get(id))
                .and_then(|v| v.get("path"))
                .and_then(serde_json::Value::as_str)
                .ok_or("No committed preview for this asset")?;
            let image = crate::engine::materials::load_image_relative(root, path)?;
            if image.width != 160 || image.height != 120 {
                return Err("Invalid catalog preview dimensions".into());
            }
            Ok(Arc::new(image))
        });
        let _previous = self.tiles.insert(id.clone(), loaded);
    }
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
            if self.compact { 62.0 } else { 94.0 },
            11.0,
        ]
    }

    pub const fn pager(self) -> [[f32; 4]; 3] {
        if self.compact {
            [
                [69.0, self.top + 13.0, 14.0, 11.0],
                [0.0; 4],
                [85.0, self.top + 13.0, 14.0, 11.0],
            ]
        } else {
            [
                [5.0, 223.0, 24.0, 11.0],
                [31.0, 223.0, 42.0, 11.0],
                [75.0, 223.0, 24.0, 11.0],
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
            super::escalators::options_bottom(self) + 3.0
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
            Catalog::Materials => self.browser.choices(ChoiceKind::Materials),
            Catalog::Models => self.browser.choices(ChoiceKind::Models),
            Catalog::Fixtures => self.browser.choices(ChoiceKind::Fixtures),
            Catalog::Doors => self.door_choices(),
        }
    }

    pub(super) fn trim_choices(&self) -> Rc<[String]> {
        self.browser.choices(ChoiceKind::Trims)
    }
    pub(super) fn browser_page(&self) -> Option<(Rc<[String]>, usize)> {
        match self.popup {
            Some(Popup::DoorAssets) => Some((self.door_choices(), 0)),
            Some(Popup::TrimFinish { page, draft: _ }) => Some((self.trim_choices(), page)),
            Some(Popup::Library {
                materials,
                page,
                wall_side: _,
            }) => Some((self.library(materials), page)),
            Some(Popup::GameplayChoices {
                choice: choice @ (GameplayChoice::EntityModel | GameplayChoice::Fixture),
                page,
            }) => Some((self.gameplay_choices(choice), page)),
            None if self.navigation.visible => None,
            None if !self.navigation.visible => Some((self.dock_choices(), self.dock.page)),
            _ => None,
        }
    }

    pub(super) fn door_choices(&self) -> Rc<[String]> {
        DOOR_PREVIEWS
            .into_iter()
            .filter(|id| id.starts_with("editor:") || self.catalog.placeable(id).is_some())
            .filter(|id| {
                format!("{} {}", id, door_name(id))
                    .to_lowercase()
                    .contains(&self.browser.query.to_lowercase())
            })
            .map(str::to_owned)
            .collect()
    }

    pub(super) fn browser_theme_label(&self) -> &str {
        let Some(id) = self.browser.themes.get(self.browser.theme) else {
            return "All themes";
        };
        self.catalog
            .themes()
            .iter()
            .find(|theme| theme.id.as_str() == id)
            .map_or(id.as_str(), |theme| theme.display_name.as_str())
    }

    pub(super) fn browser_images(&mut self) -> Vec<UiImage> {
        if self.runtime_active()
            || self.runtime_preparing()
            || (self.navigation.visible && self.popup.is_none())
        {
            return Vec::new();
        }
        let Some((ids, page)) = self.browser_page() else {
            return Vec::new();
        };
        let remaining = ids
            .get(page.saturating_mul(self.browser_page_size())..)
            .unwrap_or_default();
        let (visible, _) = remaining.split_at(remaining.len().min(self.browser_page_size()));
        self.browser.prepare_one(visible);
        let modal = self.popup.is_some();
        let trim_picker = matches!(self.popup, Some(Popup::TrimFinish { draft: _, page: _ }));
        visible
            .iter()
            .enumerate()
            .filter_map(|(index, id)| {
                let bounds = if trim_picker {
                    trim_tile_bounds(index)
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
        self.browser.theme = self
            .browser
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
            | Popup::GameplayChoices { page, choice: _ },
        ) = &mut self.popup
        {
            *page = 0;
        }
        self.dock.page = 0;
        // Search edits and paging preserve the identity of the focused control.
    }

    pub(super) fn browser_event(
        &mut self,
        event: &sdl3::event::Event,
        window: &sdl3::video::Window,
    ) -> bool {
        use sdl3::{event::Event, keyboard::Keycode};
        if self.browser_page().is_none() || self.runtime_active() || self.runtime_preparing() {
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
                if self.browser.query.len().saturating_add(text.len()) <= 96 {
                    self.browser.query.push_str(text);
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
                    self.browser.query.clear();
                } else if *key == Keycode::Backspace {
                    let _removed = self.browser.query.pop();
                } else if *key == Keycode::Escape && self.popup.is_none() && !repeat {
                    self.browser.query.clear();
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
