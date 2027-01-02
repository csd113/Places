//! Docked authoring chrome; presentation state never enters document history.
use super::{ACCENT, Action, Hit, INK, MUTED, Paint, button, rect, text};
use crate::editor::{App, browser::DockLayout, document::ObjectKind, tools::construction::Tool};
use crate::engine::render::Vertex;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::editor) enum Tab {
    #[default]
    Build,
    Assets,
    Lighting,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::editor) enum Catalog {
    #[default]
    Materials,
    Models,
    Fixtures,
    Doors,
}

impl Catalog {
    pub(in crate::editor) const fn index(self) -> usize {
        match self {
            Self::Materials => 0,
            Self::Models => 1,
            Self::Fixtures => 2,
            Self::Doors => 3,
        }
    }
}

#[derive(Default)]
pub(in crate::editor) struct State {
    pub scene: crate::editor::selection::SceneIndex,
    pub commands: super::workspace::Search,
    pub tab: Tab,
    pub catalog: Catalog,
    pub page: usize,
    pub filter: crate::editor::browser::Filter,
    saved_filters:
        std::collections::BTreeMap<(Tab, Catalog), (usize, crate::editor::browser::Filter)>,
    pub room_page: usize,
    pub script_page: usize,
    pub diagnostic_page: usize,
    pub search: bool,
    pub numeric: bool,
    pub room_surface: crate::editor::browser::RoomSurface,
}

impl State {
    pub fn show_catalog(&mut self, tab: Tab, catalog: Catalog) {
        self.search = false;
        if self.tab == tab && self.catalog == catalog {
            return;
        }
        let old = (self.page, std::mem::take(&mut self.filter));
        let _previous = self.saved_filters.insert((self.tab, self.catalog), old);
        (self.page, self.filter) = self
            .saved_filters
            .remove(&(tab, catalog))
            .unwrap_or_default();
        self.tab = tab;
        self.catalog = catalog;
    }
}

pub(super) fn shell(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    if app.document.is_none() {
        welcome(app, v, hits);
        super::region(hits, 0, super::Region::Toolbar);
        return;
    }
    toolbar(app, v, hits);
    super::region(hits, 0, super::Region::Toolbar);
    let first_tool = hits.len();
    if app.navigation.visible {
        super::navigation::draw(app, v, hits);
    } else {
        left(app, v, hits);
    }
    super::region(hits, first_tool, super::Region::Tools);
    let first_vertex = v.mark();
    let first_hit = hits.len();
    super::inspector::inspector(app, v, hits);
    super::region(hits, first_hit, super::Region::Inspector);
    anchor_right(
        app,
        v.since(first_vertex),
        hits.get_mut(first_hit..).unwrap_or_default(),
    );
    if app.compile.is_some() {
        return;
    }
    let footer_vertex = v.mark();
    let footer_hit = hits.len();
    footer(app, v, hits);
    super::region(hits, footer_hit, super::Region::Footer);
    anchor_bottom(
        app,
        v.since(footer_vertex),
        hits.get_mut(footer_hit..).unwrap_or_default(),
    );
}

fn welcome(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let layout = app.viewport.layout();
    let x = layout.right_offset().mul_add(0.5, 87.0);
    let y = layout.bottom_offset().mul_add(0.5, 34.0);
    let idle = !app.dialog_open && app.compile.is_none();
    super::rounded_rect(v, [x, y, 306.0, 203.0], super::PANEL);
    text(v, "PLACES / EDITOR", x + 14.0, y + 13.0, ACCENT, 40);
    text(v, "Create or open a map", x + 14.0, y + 30.0, INK, 64);
    for (offset, label, action) in [
        (14.0, "New Map", Action::New),
        (110.0, "Open Map", Action::Open),
        (206.0, "Project / Recover >", Action::Project),
    ] {
        button(
            v,
            hits,
            [x + offset, y + 45.0, 86.0, 19.0],
            label,
            action,
            idle,
        );
    }
    text(
        v,
        "New Map starts with a lit room and a player start.",
        x + 14.0,
        y + 73.0,
        MUTED,
        68,
    );
    rect(v, [x + 14.0, y + 90.0, 278.0, 0.5], super::LINE);
    for (offset, command, hint) in [
        (101.0, "Save Map", "Keep your editable project."),
        (114.0, "Test Map", "Walk through your latest edits."),
        (127.0, "Build Map", "Create one playable level."),
        (
            140.0,
            "Project / Export",
            "Package linked levels and editable sources.",
        ),
    ] {
        text(v, command, x + 14.0, y + offset, INK, 18);
        text(v, hint, x + 93.0, y + offset, MUTED, 49);
    }
    button(
        v,
        hits,
        [x + 14.0, y + 157.0, 80.0, 13.0],
        "Editor help >",
        Action::Help,
        true,
    );
    if app.operation_failure.is_some() {
        button(
            v,
            hits,
            [x + 210.0, y + 157.0, 82.0, 13.0],
            "Error details >",
            Action::OperationDetails,
            true,
        );
    }
    text(v, &app.visible_status(), x + 14.0, y + 181.0, INK, 69);
}

fn toolbar(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    text(v, "PLACES / EDITOR", 5.0, 4.0, ACCENT, 28);
    let Some(doc) = app.document.as_ref() else {
        return;
    };
    let offset = app.viewport.layout().right_offset();
    let project = doc.manifest().name.trim();
    let level = if doc.level_title() == doc.level_id() {
        doc.level().name.trim()
    } else {
        doc.level_title().trim()
    };
    if level.is_empty() || level == project || level == doc.level_id() {
        super::text_px(v, project, 122.0, 4.0, INK, 97.0 + offset);
    } else {
        super::text_px(
            v,
            &format!("{project} / {level}"),
            122.0,
            4.0,
            INK,
            97.0 + offset,
        );
    }
    let quality = app.viewport.lighting_quality().label();
    button(
        v,
        hits,
        [223.0 + offset, 2.0, 102.0, 11.0],
        &format!("Lighting {quality} >"),
        Action::PreviewQuality,
        !app.viewport.is_preparing() && app.compile.is_none(),
    );
    button(
        v,
        hits,
        [329.0 + offset, 2.0, 69.0, 11.0],
        if cfg!(target_os = "macos") {
            "Tools >  Cmd K"
        } else {
            "Tools >  Ctrl K"
        },
        Action::Workspace,
        app.compile.is_none(),
    );
    let saved_start = v.mark();
    text(
        v,
        if app.has_unsaved_changes() {
            "Unsaved changes"
        } else {
            "Saved"
        },
        406.0,
        4.0,
        MUTED,
        17,
    );
    anchor_right(app, v.since(saved_start), &mut []);
    let open = app.document.is_some();
    for (x, width, label, action, enabled) in toolbar_actions(app) {
        let first_vertex = v.mark();
        let first_hit = hits.len();
        button(v, hits, [x, 16.0, width, 12.0], label, action, enabled);
        if x >= 237.0 {
            anchor_right(
                app,
                v.since(first_vertex),
                hits.get_mut(first_hit..).unwrap_or_default(),
            );
        }
    }
    button(
        v,
        hits,
        [70.0, 2.0, 48.0, 11.0],
        if app.view.simple { "Basic" } else { "Advanced" },
        Action::Mode,
        open,
    );
}

fn toolbar_actions(app: &App) -> [(f32, f32, &'static str, Action, bool); 11] {
    let open = app.document.is_some();
    let idle = app.compile.is_none() && !app.dialog_open;
    [
        (5.0, 34.0, "New Map", Action::New, idle),
        (41.0, 38.0, "Open Map", Action::Open, idle),
        (
            81.0,
            38.0,
            "Save Map",
            Action::Save,
            open && app.compile.is_none(),
        ),
        (121.0, 66.0, "Open Map Folder", Action::OpenMapFolder, open),
        (
            189.0,
            22.0,
            "Undo",
            Action::Undo,
            app.document
                .as_ref()
                .is_some_and(crate::editor::Document::can_undo),
        ),
        (
            213.0,
            22.0,
            "Redo",
            Action::Redo,
            app.document
                .as_ref()
                .is_some_and(crate::editor::Document::can_redo),
        ),
        (237.0, 34.0, "Check", Action::ProjectCheck, open && idle),
        (273.0, 38.0, "Test Map", Action::Play, idle && open),
        (
            313.0,
            50.0,
            "Play Here >",
            Action::PlayOptions,
            idle && open,
        ),
        (
            365.0,
            42.0,
            if app.package_session.is_some() {
                "Update"
            } else {
                "Build Map"
            },
            Action::Build,
            idle && open,
        ),
        (409.0, 66.0, "Project/Export>", Action::Project, idle),
    ]
}

fn left(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    for (x, width, label, tab) in [
        (5.0, 24.0, "Build", Tab::Build),
        (32.0, 28.0, "Assets", Tab::Assets),
        (63.0, 36.0, "Lighting", Tab::Lighting),
    ] {
        let tab_label = if app.dock.tab == tab {
            label.to_ascii_uppercase()
        } else {
            label.to_owned()
        };
        button(
            v,
            hits,
            [x, 36.0, width, 13.0],
            &tab_label,
            Action::DockTab(tab),
            true,
        );
        if app.dock.tab == tab {
            rect(v, [x, 48.0, width, 0.8], ACCENT);
        }
    }
    let open = app.document.is_some();
    primary_tools(app, v, hits);
    super::library::draw_dock(app, v, hits);
    if app.compile.is_some() {
        return;
    }
    button(
        v,
        hits,
        DockLayout::pair(239.0, false),
        "Scene >",
        Action::SceneSearch,
        open,
    );
    button(
        v,
        hits,
        DockLayout::pair(239.0, true),
        "Layers >",
        Action::Layers,
        open,
    );
}

fn primary_tools(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let open = app.document.is_some();
    match app.dock.tab {
        Tab::Build if app.view.simple => basic_tools(app, v, hits),
        Tab::Build => {
            text(v, "GEOMETRY", 5.0, 51.0, MUTED, 23);
            for (bounds, label, action) in [
                (
                    DockLayout::pair(59.0, false),
                    "Room",
                    Action::Add(ObjectKind::Room),
                ),
                (
                    DockLayout::pair(59.0, true),
                    "Elevator",
                    Action::Elevator(crate::editor::tools::elevators::Command::Place),
                ),
                (
                    DockLayout::pair(73.0, false),
                    "Wall",
                    Action::Place(Tool::Wall),
                ),
                (
                    DockLayout::pair(73.0, true),
                    "Railing",
                    Action::Place(Tool::RailPath),
                ),
                (
                    DockLayout::pair(87.0, false),
                    "Door",
                    Action::Place(Tool::Door),
                ),
                (DockLayout::pair(87.0, true), "Arches >", Action::Arches),
                (
                    DockLayout::pair(101.0, false),
                    "Stairs >",
                    Action::StairWizard,
                ),
                (
                    DockLayout::pair(101.0, true),
                    "Deck >",
                    Action::Author(crate::editor::authoring::Command::Open(
                        crate::editor::authoring::Tool::Deck,
                    )),
                ),
                (
                    DockLayout::row(115.0),
                    "Doorway opening",
                    Action::Place(Tool::Doorway),
                ),
                (
                    DockLayout::row(129.0),
                    "Add escalator",
                    Action::Escalator(crate::editor::tools::escalators::Command::Connect),
                ),
            ] {
                button(v, hits, bounds, label, action, open);
            }
            crate::editor::tools::escalators::draw_options(app, v, hits);
        }
        Tab::Assets => {
            for (x, width, label, catalog) in [
                (5.0, 29.0, "Props", Catalog::Models),
                (36.0, 34.0, "Surface", Catalog::Materials),
                (72.0, 27.0, "Doors", Catalog::Doors),
            ] {
                button(
                    v,
                    hits,
                    [x, 55.0, width, 12.0],
                    label,
                    Action::DockCatalog(catalog),
                    open,
                );
                if app.dock.catalog == catalog {
                    rect(v, [x, 66.0, width, 0.6], ACCENT);
                }
            }
        }
        Tab::Lighting => button(
            v,
            hits,
            [5.0, 55.0, 94.0, 13.0],
            "Circuits / preview >",
            Action::Lighting(crate::editor::tools::lighting::Command::Open),
            open,
        ),
    }
}

fn basic_tools(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    text(v, "BUILD A ROOM", 5.0, 51.0, MUTED, 23);
    for (bounds, label, action) in [
        (
            DockLayout::pair(59.0, false),
            "Room",
            Action::Add(ObjectKind::Room),
        ),
        (
            DockLayout::pair(59.0, true),
            "Wall",
            Action::Place(Tool::Wall),
        ),
        (
            DockLayout::pair(73.0, false),
            "Opening",
            Action::Place(Tool::Doorway),
        ),
        (
            DockLayout::pair(73.0, true),
            "Door",
            Action::Place(Tool::Door),
        ),
        (
            DockLayout::pair(87.0, false),
            "Surface >",
            Action::DockCatalog(Catalog::Materials),
        ),
        (
            DockLayout::pair(87.0, true),
            "Prop >",
            Action::DockCatalog(Catalog::Models),
        ),
        (
            DockLayout::pair(101.0, false),
            "Light",
            Action::Place(Tool::Light),
        ),
        (
            DockLayout::pair(101.0, true),
            "Stairs >",
            Action::StairWizard,
        ),
        (
            DockLayout::row(115.0),
            "Player Start >",
            Action::Components(super::components::Section::Player.first()),
        ),
        (DockLayout::pair(129.0, false), "More >", Action::Geometry),
        (
            DockLayout::pair(129.0, true),
            "Elevator",
            Action::Elevator(crate::editor::tools::elevators::Command::Place),
        ),
    ] {
        button(v, hits, bounds, label, action, true);
    }
    crate::editor::tools::escalators::draw_options(app, v, hits);
}

fn footer(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    {
        let selected = app.selected_label();
        text(
            v,
            selected.map_or_else(
                || {
                    if app.document.is_some() {
                        "Click an object to inspect"
                    } else {
                        "Open a map for map actions"
                    }
                },
                |label| label,
            ),
            5.0,
            255.0,
            MUTED,
            27,
        );
    }
    for (x, width, label, action) in [
        (
            119.0,
            46.0,
            if app.view.grid {
                "Grid: on".into()
            } else {
                "Grid: off".into()
            },
            Action::Grid,
        ),
        (
            169.0,
            46.0,
            if app.view.snap {
                "Snap: on".into()
            } else {
                "Snap: off".into()
            },
            Action::Snap,
        ),
        (219.0, 53.0, format!("Step {:.2}m", app.step), Action::Step),
        (
            276.0,
            98.0,
            if app.viewport.environment_preview() {
                "Authored lighting".into()
            } else {
                "Neutral inspection".into()
            },
            Action::EnvironmentPreview,
        ),
        (421.0, 54.0, "Help >".into(), Action::Help),
    ] {
        let first_vertex = v.mark();
        let first_hit = hits.len();
        button(v, hits, [x, 253.0, width, 10.0], &label, action, true);
        if x >= 421.0 {
            anchor_right(
                app,
                v.since(first_vertex),
                hits.get_mut(first_hit..).unwrap_or_default(),
            );
        }
    }
    let failure = app.operation_failure.is_some();
    text(
        v,
        &app.visible_status(),
        5.0,
        265.0,
        INK,
        if failure { 109 } else { 132 },
    );
    if failure {
        let first_vertex = v.mark();
        let first_hit = hits.len();
        button(
            v,
            hits,
            [399.0, 263.0, 76.0, 9.0],
            "Error details >",
            Action::OperationDetails,
            true,
        );
        anchor_right(
            app,
            v.since(first_vertex),
            hits.get_mut(first_hit..).unwrap_or_default(),
        );
    }
}

pub(in crate::editor) fn help(v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    rect(v, [118.0, 49.0, 268.0, 182.0], super::PANEL);
    text(v, "EDITOR HELP", 128.0, 59.0, ACCENT, 60);
    for (row, line) in [
        "Opening cuts a wall. Door fits a working door.",
        "Props / Place then click a floor. Esc cancels placement.",
        "Select a room, wall or object to inspect it. F frames it.",
        "Right drag orbits. Hold right + WASDQE to fly.",
        "Middle drag pans. Wheel zooms. Esc cancels a gesture.",
        "Arrows move / Page Up-Down height / R rotate / +/- scale",
        "Cmd/Ctrl K searches all tools. Shift + Cmd/Ctrl M changes mode.",
        "Cmd/Ctrl S save / Z undo / Shift Z redo / D duplicate",
        "Tab / Shift Tab focus / Enter activate / Esc cancel",
        "Check saves and validates. Test Map plays unsaved edits.",
        "Build Map saves and builds one playable level.",
        "Open Map Folder shows project files or the package.",
        "Project/Export packages all linked levels and sources.",
    ]
    .into_iter()
    .enumerate()
    {
        text(
            v,
            line,
            128.0,
            f32::from(u16::try_from(row).unwrap_or(0)).mul_add(10.5, 76.0),
            INK,
            63,
        );
    }
    button(
        v,
        hits,
        [320.0, 216.0, 55.0, 11.0],
        "Close",
        Action::ClosePopup,
        true,
    );
}

pub(super) fn anchor_right(app: &App, vertices: &mut [Vertex], hits: &mut [Hit]) {
    let offset = app.viewport.layout().right_offset();
    for vertex in vertices {
        vertex.pos[0] += offset;
    }
    for hit in hits {
        hit.rect[0] += offset;
    }
}

pub(in crate::editor) fn anchor_bottom(app: &App, vertices: &mut [Vertex], hits: &mut [Hit]) {
    let offset = app.viewport.layout().bottom_offset();
    for vertex in vertices {
        vertex.pos[1] += offset;
    }
    for hit in hits {
        hit.rect[1] += offset;
    }
}
