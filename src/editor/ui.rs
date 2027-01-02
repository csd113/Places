//! One visible workspace snapshot for drawing, focus, pointer input and inspection.

use crate::engine::font::get_white_uv;
use crate::engine::render::Vertex;

use super::App;
use super::document::{ObjectId, ObjectKind};

mod build_progress;
pub(super) mod components;
mod controls;
pub(super) mod dock;
pub(super) mod gameplay;
mod geometry;
mod inspector;
pub(super) mod layout;
pub(super) mod library;
mod navigation;
pub(super) mod prop_hunt;
mod runtime;
pub(super) mod safety;
mod scripts;
mod transform;
mod workspace;
pub(super) use scripts::{draw as scripts_popup, script_context};
pub(super) use transform::draw as transform_popup;
pub(super) use workspace::Search;
pub(super) use workspace::draw as workspace_popup;

pub(super) use gameplay::{action_popup, choices_popup, create_popup, gameplay_popup};
pub(super) use geometry::{arches_popup, geometry_popup, shape_popup};
pub(super) use library::draw_library as library_popup;
pub(super) use safety::safety_popup;

pub(super) const AXIS_COLORS: [[f32; 4]; 3] = [
    [1.0, 0.25, 0.2, 1.0],
    [0.35, 1.0, 0.35, 1.0],
    [0.3, 0.55, 1.0, 1.0],
];

pub(super) const INK: [f32; 4] = [0.94, 0.97, 1.0, 1.0];
pub(super) const MUTED: [f32; 4] = [0.68, 0.77, 0.85, 1.0];
pub(super) const ERROR: [f32; 4] = [0.99, 0.74, 0.61, 1.0];
pub(super) const ACCENT: [f32; 4] = [0.48, 0.89, 0.83, 1.0];
pub(super) const PANEL: [f32; 4] = [0.14, 0.17, 0.21, 1.0];
pub(super) const SURFACE: [f32; 4] = [0.20, 0.24, 0.29, 1.0];
const LINE: [f32; 4] = [0.235, 0.30, 0.37, 1.0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    PropHunt(super::tools::prop_hunt::Command),
    Workspace,
    CommandSearch,
    CommandPage(bool),
    Help,
    DockTab(dock::Tab),
    DockCatalog(dock::Catalog),
    DockChoose(usize),
    Asset(super::actions::assets::Operation),
    BrowserSearch,
    Sign(super::tools::signs::Command),
    Place(super::tools::construction::Tool),
    ChainWalls,
    CancelPlacement,
    ApplyPlacement,
    Layers,
    Layer(usize),
    Isolate,
    ShowAll,
    Lock,
    ThumbnailSize,
    Flicker(super::tools::flicker::Command),
    Lighting(super::tools::lighting::Command),
    Duct(super::tools::ducts::Command),
    Reuse(super::tools::reuse::Command),
    Author(super::authoring::Command),
    TrimFinish(usize),
    Elevator(super::tools::elevators::Command),
    Escalator(super::tools::escalators::Command),
    Project,
    ProjectField(super::projects::Field),
    ProjectApply,
    ProjectInput,
    ProjectEntry,
    ProjectMenuEntryOnly,
    MapCrosshair,
    MapSaving,
    AddCheckpoint,
    TriggerCheckpoint,
    Thumbnail,
    ThumbnailChoose,
    ThumbnailRemove,
    ProjectMembers,
    ProjectFilter,
    ProjectPage(bool),
    ProjectSelect(usize),
    ProjectCheck,
    PlayExport,
    ExportFolder,
    BuildDetails,
    CopyBuildError,
    ExportBuildLog,
    OperationDetails,
    OperationPage(bool),
    OperationDismiss,
    Scripts,
    Behavior(super::tools::behavior::Command),
    Cinematic(super::tools::cinematics::Command),
    Template(super::tools::templates::Command),
    ScriptNew,
    ScriptOpen(usize),
    ScriptScope(super::tools::scripting::Command),
    ScriptPage(bool),
    ScriptCheck,
    ScriptDiagnostics,
    ScriptLink,
    ScriptHandler(usize),
    Capture,
    Navigation,
    NavBake,
    CancelNavigation,
    NavAgent(bool),
    NavPick(bool),
    NavUseAgent,
    NavCoverage,
    NavSlice(bool),
    NavAllFloors,
    NavClear,
    Create,
    OpenPhysicsProp,
    TogglePhysicsPropLock,
    TogglePhysicsPropPickup,
    TogglePhysicsPropNpcOnly,
    PlacePhysicsProp,
    Gameplay,
    GameplayActions,
    Components(components::Page),
    SaveGameModePreset,
    ApplyGameModePreset(usize),
    NewGameMode,
    SetZombieHorde(bool),
    AddHordeRewardSwitch,
    SelectHordeRewardSwitch(usize),
    SetHordeReward(Option<crate::engine::level::zombie_horde::Reward>),
    SetHordeWindow {
        wall: usize,
        opening: usize,
        exterior: Option<crate::engine::level::zombie_horde::ExteriorSide>,
    },
    SetHordeBoardCount {
        wall: usize,
        opening: usize,
        count: u8,
    },
    HordeSpawnWindows {
        spawn: Option<usize>,
        page: usize,
    },
    LinkHordeSpawn {
        spawn: usize,
        wall: usize,
        opening: usize,
    },
    RemoveHordeSpawn(usize),
    ComponentField(super::document::components::Field),
    ComponentChoose(usize),
    ComponentChoicePage(bool),
    ComponentApply,
    ComponentAdd(super::document::components::Capability),
    ComponentRemove(super::document::components::Capability),
    ComponentVariant(super::document::components::VariantCommand),
    StateAdd,
    StateRemove(usize),
    BindingSelect(bool),
    BindingNew,
    BindingRemove,
    ConditionChoose(usize),
    ConditionRemove(usize),
    CatalogFixedShape,
    AttachedLightAdd,
    AttachedLightRemove(usize),
    GamePick(super::actions::gameplay::GameplayChoice),
    GameChoose(super::actions::gameplay::GameplayChoice, usize),
    GameSetting(super::document::GameplaySetting),
    EmitterClock,
    EmitterReset,
    RemoveTriggerStep(usize),
    EnvironmentPreview,
    PreviewQuality,
    MountSurface,
    MountTarget(super::document::mounting::Target),
    MountApply,
    ToggleFeltlingElf,
    ToggleLightMount,
    IgnoreFinding,
    ClearFindingIgnore,
    IgnoredFindings,
    New,
    Open,
    OpenProjectFolder,
    OpenMapFile,
    OpenMapFolder,
    Save,
    Undo,
    Redo,
    CheckSavedLevels,
    BuildLevel(usize),
    CancelLevelCheck,
    Build,
    Play,
    PlayOptions,
    PlayCamera,
    PlayFloor,
    PlayerPick,
    PlayerFace,
    Spawns,
    Spawn(super::tools::spawns::Command),
    Cancel,
    Stop,
    Add(ObjectKind),
    StairWizard,
    StairFloor(bool),
    StairAddUpper,
    StairPreview,
    StairApply,
    Geometry,
    Arches,
    Shape,
    CutOpening,
    UpperFloor,
    Safety,
    Finding(bool),
    PreviewFix,
    ChooseFix,
    PreviewGroup,
    CancelSafety,
    CancelFix,
    ApplyFix,
    InspectFinding,
    Select(ObjectId),
    SelectRooms,
    RoomPage(bool),
    PerimeterWalls,
    SceneSearch,
    ScenePage(bool),
    PreviewSound(usize),
    StopPreviewSound,
    Duplicate,
    Delete,
    Focus,
    Grid,
    Mode,
    Snap,
    Step,
    Field(usize),
    NumberApply,
    NumberCancel,
    Transform,
    TransformField(usize),
    TransformEdit,
    TransformPreview,
    TransformApply,
    Physical(super::tools::physical::Command),
    Logic(super::tools::logic::Command),
    Nudge(usize, bool),
    Assets,
    BrowserTheme,
    MaterialTarget,
    DoorAssets,
    Materials,
    WallSideMaterials(super::document::wall_edit::WallSide),
    ResetWallSideMaterial,
    ChooseAsset(usize),
    Page(bool),
    ClosePopup,
    ConfirmSave,
    ConfirmDiscard,
    ConfirmCancel,
}

pub(super) use controls::{ControlId, FieldInfo, Region, object_target, unit};

/// Positions are presentation only. A command can appear in both the inspector
/// and a toolbar, and moves when the window or DPI changes.
#[derive(Default)]
pub(super) struct Chrome {
    pub vertices: Vec<Vertex>,
    pub controls: Vec<Hit>,
    refresh: Refresh,
    pub press: Press,
    pub hover: Option<ControlId>,
}

#[derive(Default, PartialEq, Eq)]
enum Refresh {
    #[default]
    Layout,
    AfterMotion,
    Current,
}

#[derive(Default)]
pub(super) enum Press {
    #[default]
    Idle,
    Control {
        id: ControlId,
        target: Option<String>,
        revision: Option<super::document::EditRevision>,
        selection: Option<ObjectId>,
        enabled: bool,
    },
    Scene(Option<super::document::EditRevision>),
    Dialog,
}

pub(super) struct Hit {
    pub id: ControlId,
    pub rect: [f32; 4],
    pub action: Action,
    pub label: String,
    pub enabled: bool,
}

impl Hit {
    pub const fn center(&self) -> [f32; 2] {
        [
            self.rect[2].mul_add(0.5, self.rect[0]),
            self.rect[3].mul_add(0.5, self.rect[1]),
        ]
    }

    pub fn horizontal_fraction(&self, x: f32) -> f32 {
        ((x - self.rect[0]) / self.rect[2]).clamp(0.0, 1.0)
    }

    pub fn contains(&self, [x, y]: [f32; 2]) -> bool {
        let [left, top, width, height] = self.rect;
        x >= left && x < left + width && y >= top && y < top + height
    }
}

pub(super) struct Paint<'a>(pub &'a mut Vec<Vertex>);

impl Paint<'_> {
    const fn mark(&self) -> usize {
        self.0.len()
    }

    fn since(&mut self, start: usize) -> &mut [Vertex] {
        self.0.get_mut(start..).unwrap_or_default()
    }
}

fn quad(
    vertices: &mut Vec<Vertex>,
    [left, top, width, height]: [f32; 4],
    color: [f32; 4],
    uv: [f32; 4],
) {
    let [u0, v0, u1, v1] = uv;
    for (pos, tex) in [
        ([left, top, 0.0], [u0, v0]),
        ([left + width, top, 0.0], [u1, v0]),
        ([left + width, top + height, 0.0], [u1, v1]),
        ([left, top, 0.0], [u0, v0]),
        ([left + width, top + height, 0.0], [u1, v1]),
        ([left, top + height, 0.0], [u0, v1]),
    ] {
        vertices.push(Vertex {
            pos,
            color,
            uv: tex,
            ..Vertex::UNLIT
        });
    }
}

fn draw_rect(vertices: &mut Vec<Vertex>, bounds: [f32; 4], color: [f32; 4]) {
    quad(vertices, bounds, color, get_white_uv());
}

pub(super) fn rect(paint: &mut Paint<'_>, bounds: [f32; 4], color: [f32; 4]) {
    draw_rect(paint.0, bounds, color);
}

pub(super) fn dim_window(app: &App, vertices: &mut Paint<'_>, opacity: f32) {
    rect(
        vertices,
        app.viewport.layout().modal_backdrop(),
        [0.0, 0.0, 0.0, opacity],
    );
}

pub(super) fn text(
    vertices: &mut Paint<'_>,
    value: &str,
    x: f32,
    y: f32,
    color: [f32; 4],
    limit: usize,
) {
    // The editor glyph advances four pixels; treat `limit` as that many
    // characters instead of the former 3.5 px approximation.
    let max_width = f32::from(u16::try_from(limit).unwrap_or(u16::MAX)).mul_add(4.0, 0.0);
    text_px(vertices, value, x, y, color, max_width);
}

/// Draws one line fitted to a measured pixel width.
pub(super) fn text_px(
    paint: &mut Paint<'_>,
    value: &str,
    x: f32,
    y: f32,
    color: [f32; 4],
    max_width: f32,
) {
    let clamped_width = max_width.min(475.0 - x).max(0.0);
    let fitted = crate::engine::render::text::fit_text(value, clamped_width, 0.5);
    let mut cursor = x;
    for character in fitted.chars() {
        bitmap_glyph(paint.0, character, cursor, y, color);
        cursor += 4.0;
    }
}

/// Draw a measured detail line at the existing glyph size without ellipsizing it.
pub(super) fn exact_text(paint: &mut Paint<'_>, value: &str, [x, y]: [f32; 2], color: [f32; 4]) {
    let mut cursor = x;
    for character in value.chars() {
        if character == '—' {
            draw_rect(paint.0, [cursor, y + 3.3, 4.0, 0.75], color);
        } else {
            bitmap_glyph(paint.0, character, cursor, y, color);
        }
        cursor += 4.0;
    }
}

fn bitmap_glyph(vertices: &mut Vec<Vertex>, character: char, x: f32, y: f32, color: [f32; 4]) {
    let ascii = u8::try_from(character)
        .ok()
        .filter(|c| (32..=126).contains(c))
        .unwrap_or(b'?');
    if ascii != b' ' {
        let index = ascii.saturating_sub(32);
        let col = f32::from(index % 16);
        let row = f32::from(index / 16);
        let uv = [col / 16.0, row / 8.0, (col + 1.0) / 16.0, (row + 1.0) / 8.0];
        quad(vertices, [x, y, 4.0, 7.0], color, uv);
    }
}

const MIN_BUTTON_INSET: f32 = 1.5;

fn button_inset(label: &str, width: f32) -> Option<f32> {
    let spare = width - crate::engine::render::text::text_width(label, 0.5);
    let inset = spare * 0.5;
    (inset >= MIN_BUTTON_INSET).then_some(inset.min(3.0))
}

/// Rounded slate controls share a visible baseline; the primary test is emphasized.
/// The entire supplied rectangle remains a keyboard/pointer target.
pub(super) fn button(
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    bounds: [f32; 4],
    label: &str,
    action: Action,
    active: bool,
) {
    let [x, y, width, height] = bounds;
    hits.push(Hit {
        id: ControlId::popup(action),
        rect: bounds,
        action,
        label: label.to_owned(),
        enabled: active,
    });
    let primary = active && matches!(action, Action::Play | Action::Stop | Action::PerimeterWalls);
    if primary || (active && action == Action::New && height >= 18.0) {
        rounded_rect(vertices, bounds, [0.20, 0.43, 0.43, 1.0]);
    } else {
        rounded_rect(vertices, bounds, if active { SURFACE } else { PANEL });
        rect(
            vertices,
            [x + 2.0, y + height - 0.65, (width - 4.0).max(0.0), 0.4],
            LINE,
        );
    }
    // Measure in the same logical coordinates as the hit rectangle. Keep
    // normal rows left aligned, sharing spare pixels on tight controls.
    let top = (height - 7.0).mul_add(0.5, y);
    let color = if active { INK } else { MUTED };
    if let Some(inset) = button_inset(label, width) {
        exact_text(vertices, label, [x + inset, top], color);
    } else {
        // Free-form names and field contents can exceed the available space.
        text_px(
            vertices,
            label,
            x + MIN_BUTTON_INSET,
            top,
            color,
            (-2.0_f32).mul_add(MIN_BUTTON_INSET, width),
        );
    }
}

pub(super) fn popup_slider(
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    bounds: [f32; 4],
    fraction: f32,
    action: Action,
) {
    let [x, y, width, height] = bounds;
    popup_button(vertices, hits, bounds, "", action);
    let center = height.mul_add(0.5, y);
    let travel = width * fraction.clamp(0.0, 1.0);
    rect(vertices, [x, center - 0.7, width, 1.4], MUTED);
    rect(vertices, [x, center - 0.7, travel, 1.4], ACCENT);
    let knob = (x + travel - 2.0).clamp(x, x + (width - 4.0).max(0.0));
    rounded_rect(vertices, [knob, center - 4.0, 4.0, 8.0], INK);
}

fn rounded_rect(
    paint: &mut Paint<'_>,
    [origin_x, origin_y, width, height]: [f32; 4],
    color: [f32; 4],
) {
    let vertices = &mut *paint.0;
    // A small chamfer keeps the shared quad renderer and avoids a heavy box edge.
    let edge = 1.5_f32.min(height * 0.25).min(width * 0.25);
    draw_rect(
        vertices,
        [origin_x + edge, origin_y, edge.mul_add(-2.0, width), height],
        color,
    );
    draw_rect(
        vertices,
        [origin_x, origin_y + edge, width, edge.mul_add(-2.0, height)],
        color,
    );
    for (left, top, offset_x, offset_y) in [
        (origin_x + edge, origin_y + edge, -edge, -edge),
        (origin_x + width - edge, origin_y + edge, edge, -edge),
        (origin_x + edge, origin_y + height - edge, -edge, edge),
        (
            origin_x + width - edge,
            origin_y + height - edge,
            edge,
            edge,
        ),
    ] {
        let [white_u, white_v, _, _] = get_white_uv();
        for pos in [
            [left, top, 0.0],
            [left + offset_x, top, 0.0],
            [left, top + offset_y, 0.0],
        ] {
            vertices.push(Vertex {
                pos,
                color,
                uv: [white_u, white_v],
                ..Vertex::UNLIT
            });
        }
    }
}

pub(super) fn feedback_height(app: &App) -> Option<f32> {
    app.compile.as_ref().map(build_progress::height)
}

impl App {
    pub(super) const fn invalidate_chrome(&mut self) {
        self.chrome.refresh = Refresh::Layout;
    }

    /// A run of absolute pointer samples uses the same control positions.
    /// Repaint for the next draw or input edge, preserving any stronger
    /// invalidation caused by a resize, document change or completed job.
    pub(super) const fn repaint_after_motion(&mut self) {
        if matches!(self.chrome.refresh, Refresh::Current) {
            self.chrome.refresh = Refresh::AfterMotion;
        }
    }

    pub(super) fn refresh_motion_layout(&mut self) {
        if matches!(self.chrome.refresh, Refresh::Layout) {
            self.refresh_chrome();
        }
    }

    pub(super) const fn needs_ui_tick(&self) -> bool {
        self.browser.pending()
    }

    pub(super) fn refresh_chrome(&mut self) {
        if matches!(self.chrome.refresh, Refresh::Current) {
            return;
        }
        let mut vertices = std::mem::take(&mut self.chrome.vertices);
        let mut hits = std::mem::take(&mut self.chrome.controls);
        vertices.clear();
        hits.clear();
        background(self, &mut vertices);
        let start = vertices.len();
        layout_controls(self, &mut Paint(&mut vertices), &mut hits, start);
        if let Some(message) = hits
            .iter()
            .find(|hit| Some(hit.id) == self.chrome.hover)
            .and_then(|hit| hit.reason(self))
        {
            let layout = self.viewport.layout();
            let [x, y] = layout.point([82.0, 18.0], true);
            let offset = vertices.len();
            let mut paint = Paint(&mut vertices);
            rect(&mut paint, [0.0, 0.0, 316.0, 14.0], [0.08, 0.11, 0.15, 1.0]);
            text(&mut paint, message, 5.0, 3.5, ERROR, 76);
            for vertex in paint.since(offset) {
                vertex.pos[0] = vertex.pos[0].mul_add(layout.scale, x);
                vertex.pos[1] = vertex.pos[1].mul_add(layout.scale, y);
            }
        }
        if let Some(focused) = hits.iter().find(|hit| Some(hit.id) == self.ui_focus) {
            ring(&mut vertices, focused, self.viewport.layout().scale);
        } else {
            self.ui_focus = None;
        }
        self.chrome.vertices = vertices;
        self.chrome.controls = hits;
        self.chrome.refresh = Refresh::Current;
    }
}

fn layout_controls(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>, start: usize) {
    let testing = app.runtime_active() || app.runtime_preparing();
    let modal_start = if testing {
        let first = runtime::draw(app, v, hits);
        region(hits, 0, Region::Test);
        first
    } else {
        dock::shell(app, v, hits);
        let tools = hits.len();
        super::tools::construction::draw(app, v, hits);
        if app.lighting.painting || app.lighting.preview_off {
            super::tools::lighting::toolbar(app, v, hits);
        }
        region(hits, tools, Region::Placement);
        let first = v.mark();
        if let Some(popup) = &app.popup {
            popup.draw(app, v, hits);
        }
        first
    };
    let overlay = (v.mark(), hits.len());
    if !testing {
        build_progress::draw(app, v, hits);
        region(hits, overlay.1, Region::Progress);
        dock::anchor_bottom(
            app,
            v.since(overlay.0),
            hits.get_mut(overlay.1..).unwrap_or_default(),
        );
    }
    let layout = app.viewport.layout();
    let feedback_top =
        feedback_height(app).map(|height| height.mul_add(-layout.scale, layout.bounds[3]));
    for (index, hit) in hits.iter_mut().enumerate() {
        hit.rect = layout.rect(
            hit.rect,
            !testing && app.popup.is_some() && index < overlay.1,
        );
    }
    if let Some(top) = feedback_top {
        hits.retain(|hit| hit.id.region == Region::Progress || hit.rect[1] + hit.rect[3] <= top);
    }
    let modal = app.popup.is_some() || app.runtime_active();
    for (index, vertex) in v.0.iter_mut().enumerate().skip(start) {
        let [x, y] = layout.point(
            [vertex.pos[0], vertex.pos[1]],
            modal && index >= modal_start && index < overlay.0,
        );
        vertex.pos[0] = x;
        vertex.pos[1] = y;
    }
}

fn region(hits: &mut [Hit], start: usize, area: Region) {
    for hit in hits.iter_mut().skip(start) {
        hit.id.region = area;
    }
}

fn background(app: &App, vertices: &mut Vec<Vertex>) {
    let layout = app.viewport.layout();
    let [left, top, right, bottom] = layout.bounds;
    if app.document.is_none() {
        draw_rect(
            vertices,
            [left, top, right - left, bottom - top],
            [0.07, 0.09, 0.12, 1.0],
        );
        return;
    }
    let [view_left, view_top, view_right, view_bottom] = layout.viewport();
    for bounds in [
        [left, top, right - left, view_top - top],
        [left, view_bottom, right - left, bottom - view_bottom],
    ] {
        draw_rect(vertices, bounds, PANEL);
    }
    if !app.runtime_active() && !app.runtime_preparing() {
        for bounds in [
            [left, view_top, view_left - left, view_bottom - view_top],
            [
                view_right,
                view_top,
                right - view_right,
                view_bottom - view_top,
            ],
        ] {
            draw_rect(vertices, bounds, PANEL);
        }
        for x in [view_left - 0.4, view_right] {
            draw_rect(vertices, [x, view_top, 0.4, view_bottom - view_top], LINE);
        }
    }
}

fn ring(vertices: &mut Vec<Vertex>, hit: &Hit, scale: f32) {
    let [left, top, width, height] = hit.rect;
    let edge = 0.75 * scale;
    for bounds in [
        [left, top, width, edge],
        [left, top + height - edge, width, edge],
        [left, top, edge, height],
        [left + width - edge, top, edge, height],
    ] {
        draw_rect(vertices, bounds, ACCENT);
    }
}
pub(super) fn popup_button(
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    bounds: [f32; 4],
    label: &str,
    action: Action,
) {
    button(v, hits, bounds, label, action, true);
}
