//! Editor commands; each document mutation enters the same undo history.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::engine::paths;
use sdl3::video::Window;

use super::App;
use super::document::{Document, ObjectId, ObjectKind, wall_edit::WallSide};
use super::operation_feedback::{self, Issue, Kind as OperationKind};
use super::process::{BuildOutcome, CompileJob, PlayJob, PlayOutcome};
use super::ui::{self, Action, Hit};

#[derive(Clone)]
pub(super) enum Pending {
    New(PathBuf, super::document::NewLevel),
    Open,
    Close,
}

pub(super) enum Popup {
    Open,
    Workspace,
    Help,
    PlayOptions,
    WallSigns,
    Layers,
    Flicker,
    Lighting,
    Template,
    Behavior,
    Cinematics,
    Stairs(Box<super::stairs::Wizard>),
    DoorAssets,
    Bakes,
    Elevators,
    Authoring,
    AuthoringForm(Box<super::authoring::Draft>),
    TrimFinish {
        draft: Box<super::authoring::Draft>,
        page: usize,
    },
    SceneSearch(String),
    Transform(Box<super::transform::Draft>),
    Duct(Box<super::ducts::Draft>),
    Reuse(Box<super::reuse::Draft>),
    Project,
    Thumbnail,
    ProjectText {
        field: super::projects::Field,
        value: String,
        error: Option<String>,
    },
    OperationDetails,
    Scripts,
    ScriptEdit {
        path: String,
        cursor: usize,
        scroll: usize,
        all: bool,
    },
    ScriptHandlers {
        path: String,
        names: Vec<String>,
        page: usize,
    },
    ScriptDiagnostics,
    Unsaved(Pending),
    Number {
        field: usize,
        value: String,
        touched: bool,
        error: Option<String>,
    },
    Library {
        materials: bool,
        page: usize,
        wall_side: Option<(usize, WallSide)>,
    },
    Geometry,
    Arches,
    Create,
    PhysicsProp {
        model: String,
        options: super::document::physics_placement::Options,
        pickup_available: bool,
    },
    Gameplay {
        page: usize,
    },
    GameplayActions,
    Components {
        page: usize,
    },
    HordeSpawnWindows {
        spawn: Option<usize>,
        page: usize,
    },
    ComponentText {
        field: super::document::components::Field,
        value: String,
        page: usize,
        error: Option<String>,
    },
    GameplayChoices {
        choice: super::gameplay_actions::GameplayChoice,
        page: usize,
    },
    Shape,
    Safety {
        index: usize,
        preview: bool,
    },
}

impl Popup {
    pub(super) const fn number(field: usize, value: String) -> Self {
        Self::Number {
            field,
            value,
            touched: false,
            error: None,
        }
    }

    pub(super) const fn is_number(&self) -> bool {
        matches!(
            self,
            Self::Number {
                field: _,
                value: _,
                touched: _,
                error: _
            }
        )
    }

    pub fn draw(&self, app: &App, v: &mut Vec<crate::engine::render::Vertex>, hits: &mut Vec<Hit>) {
        hits.clear();
        if matches!(self, Self::Lighting) {
            super::lighting::draw(app, v, hits);
            return;
        }
        if matches!(self, Self::Flicker) {
            super::flicker::draw(app, v, hits);
            return;
        }
        if matches!(self, Self::Template) {
            super::templates::draw(app, v, hits);
            return;
        }
        if matches!(self, Self::Cinematics) {
            super::cinematics::draw(app, v, hits);
            return;
        }
        if matches!(self, Self::Behavior) {
            super::behavior::draw(app, v, hits);
            return;
        }
        if let Self::Stairs(wizard) = self {
            super::stairs::draw(app, v, hits, wizard);
            return;
        }
        if matches!(self, Self::Bakes) {
            super::bakes::draw(app, v, hits);
            return;
        }
        if matches!(self, Self::Elevators) {
            super::elevators::draw(app, v, hits);
            return;
        }
        if matches!(self, Self::Authoring | Self::AuthoringForm(_)) {
            super::authoring::draw(app, v, hits);
            return;
        }
        if let Self::TrimFinish { draft, page } = self {
            super::authoring::draw_trim_finish(app, draft, *page, v, hits);
            return;
        }
        if let Self::Reuse(draft) = self {
            super::reuse::draw(app, draft, v, hits);
            return;
        }
        if let Self::Duct(draft) = self {
            super::ducts::draw(draft, v, hits);
            return;
        }
        if let Self::Transform(draft) = self {
            ui::transform_popup(draft, v, hits, app.focused_action());
            return;
        }
        if self.draw_project_content(app, v, hits) {
            return;
        }
        if matches!(
            self,
            Self::Scripts
                | Self::ScriptEdit {
                    path: _,
                    cursor: _,
                    scroll: _,
                    all: _
                }
                | Self::ScriptHandlers {
                    path: _,
                    names: _,
                    page: _
                }
                | Self::ScriptDiagnostics
        ) {
            ui::scripts_popup(app, v, hits);
            return;
        }
        if let Self::Safety { index, preview } = self {
            ui::safety_popup(app, v, hits, *index, *preview);
            return;
        }
        ui::rect(v, [0.0, 0.0, 480.0, 272.0], [0.0, 0.0, 0.0, 0.6]);
        ui::rect(
            v,
            [
                130.0,
                65.0,
                260.0,
                if matches!(self, Self::PlayOptions) {
                    190.0
                } else if matches!(self, Self::Create) {
                    184.0
                } else {
                    146.0
                },
            ],
            [0.105, 0.14, 0.185, 1.0],
        );
        self.draw_content(app, v, hits);
    }

    fn draw_project_content(
        &self,
        app: &App,
        v: &mut Vec<crate::engine::render::Vertex>,
        hits: &mut Vec<Hit>,
    ) -> bool {
        if matches!(
            self,
            Self::Project
                | Self::Thumbnail
                | Self::ProjectText {
                    field: _,
                    value: _,
                    error: _
                }
        ) {
            super::projects::draw(app, v, hits);
        } else if matches!(self, Self::OperationDetails) {
            operation_feedback::draw_details(app, v, hits);
        } else {
            return false;
        }
        true
    }

    fn draw_content(
        &self,
        app: &App,
        v: &mut Vec<crate::engine::render::Vertex>,
        hits: &mut Vec<Hit>,
    ) {
        match self {
            Self::Workspace => ui::workspace_popup(app, v, hits),
            Self::Help => ui::dock::help(v, hits),
            Self::Open => super::projects::draw_open(v, hits),
            Self::PlayOptions => super::play_here::draw(v, hits),
            Self::WallSigns => super::signs::draw(app, v, hits),
            Self::Layers => super::focus::draw(app, v, hits),
            Self::SceneSearch(value) => super::selection::draw_search(app, v, hits, value),
            Self::Lighting
            | Self::Flicker
            | Self::Template
            | Self::Behavior
            | Self::Cinematics
            | Self::Stairs(_)
            | Self::Bakes
            | Self::Elevators
            | Self::Authoring
            | Self::AuthoringForm(_)
            | Self::TrimFinish { draft: _, page: _ }
            | Self::Transform(_)
            | Self::Duct(_)
            | Self::Reuse(_)
            | Self::Project
            | Self::Thumbnail
            | Self::ProjectText {
                field: _,
                value: _,
                error: _,
            }
            | Self::OperationDetails
            | Self::Scripts
            | Self::ScriptEdit {
                path: _,
                cursor: _,
                scroll: _,
                all: _,
            }
            | Self::ScriptHandlers {
                path: _,
                names: _,
                page: _,
            }
            | Self::ScriptDiagnostics
            | Self::Safety {
                index: _,
                preview: _,
            } => {}
            Self::Create => ui::create_popup(v, hits),
            Self::PhysicsProp {
                model,
                options,
                pickup_available,
            } => ui::gameplay::physics_prop_popup(v, hits, model, *options, *pickup_available),
            Self::Gameplay { page } => ui::gameplay_popup(app, v, hits, *page),
            Self::GameplayActions => ui::action_popup(v, hits),
            Self::Components { page } => ui::components::draw(app, v, hits, *page),
            Self::HordeSpawnWindows { spawn, page } => {
                ui::components::horde_spawns::draw_windows(app, v, hits, *spawn, *page);
            }
            Self::ComponentText {
                field,
                value,
                page: _,
                error,
            } => {
                ui::components::draw_text(v, hits, *field, value, error.as_deref());
            }
            Self::GameplayChoices { choice, page } => {
                ui::choices_popup(app, v, hits, *choice, *page);
            }
            Self::Geometry => ui::geometry_popup(app, v, hits),
            Self::Arches => ui::arches_popup(v, hits),
            Self::Shape => ui::shape_popup(app, v, hits),
            Self::Unsaved(_) => draw_unsaved_prompt(v, hits),
            Self::Number {
                value,
                field,
                touched: _,
                error,
            } => draw_number(app, v, value, *field, error.as_deref()),
            Self::DoorAssets => ui::library::draw_grid(app, v, hits, &app.door_choices(), 0, None),
            Self::Library {
                materials,
                page,
                wall_side: _,
            } => ui::library_popup(app, v, hits, *materials, *page),
        }
    }
}

fn draw_unsaved_prompt(v: &mut Vec<crate::engine::render::Vertex>, hits: &mut Vec<Hit>) {
    ui::text(
        v,
        "Save changes before continuing?",
        140.0,
        80.0,
        ui::INK,
        60,
    );
    ui::text(
        v,
        "All dirty levels are protected.",
        140.0,
        96.0,
        ui::INK,
        60,
    );
    for (x, label, action) in [
        (140.0, "Save", Action::ConfirmSave),
        (218.0, "Discard", Action::ConfirmDiscard),
        (296.0, "Cancel", Action::ConfirmCancel),
    ] {
        ui::popup_button(v, hits, [x, 130.0, 70.0, 15.0], label, action);
    }
}

fn draw_number(
    app: &App,
    vertices: &mut Vec<crate::engine::render::Vertex>,
    value: &str,
    field: usize,
    error: Option<&str>,
) {
    ui::exact_text(vertices, app.field_label(field), [140.0, 80.0], ui::INK);
    ui::exact_text(
        vertices,
        "Enter to apply / Esc to cancel",
        [140.0, 91.0],
        ui::MUTED,
    );
    let color = [0.4, 0.9, 0.72, 1.0];
    if let Some((split, _next)) = value.char_indices().nth(60)
        && let Some((first, rest)) = value.split_at_checked(split)
    {
        ui::exact_text(vertices, first, [140.0, 103.0], color);
        ui::exact_text(vertices, rest, [140.0, 112.0], color);
    } else {
        ui::exact_text(vertices, value, [140.0, 104.0], color);
    }
    if let Some(message) = error {
        operation_feedback::draw_field_error(vertices, message, [140.0, 120.0], 57, 7);
    } else {
        draw_numeric_hint(vertices);
    }
}

impl App {
    pub(super) fn create_project(&mut self, path: &Path) -> Result<(), String> {
        let id = format!(
            "room_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let document = Document::create(path, &id, &name)?;
        self.document = Some(document);
        self.package_session = None;
        self.focus = super::focus::Focus::default();
        self.reset_map_selection();
        self.changed();
        self.viewport.frame_all();
        self.status = format!("Created {name}. Add geometry or props; click values to edit.");
        Ok(())
    }

    pub(super) fn request(&mut self, pending: Pending) {
        self.stop_runtime();
        if self.compile.is_some() || self.play.is_some() {
            self.status =
                "Cancel the build or stop play before switching projects or closing.".into();
        } else if self.has_unsaved_changes() {
            self.popup = Some(Popup::Unsaved(pending));
        } else {
            self.perform(pending);
        }
    }

    fn perform(&mut self, pending: Pending) {
        match pending {
            Pending::Close => self.closing = true,
            Pending::Open => self.popup = Some(Popup::Open),
            Pending::New(parent, level) => match self
                .new_project_parent(&parent)
                .and_then(|resolved| level.create(&resolved))
            {
                Ok(document) => {
                    self.install_document(document);
                    self.status = format!("Created {}", level.title);
                }
                Err(error) => self.report(Err(error)),
            },
        }
    }

    pub(super) fn choose_project_folder(
        &mut self,
        window: &Window,
        new: Option<super::document::NewLevel>,
    ) {
        if self.dialog_open {
            return;
        }
        let sender = self.dialog_sender.clone();
        let start = self
            .document
            .as_ref()
            .filter(|_| new.is_none() || self.package_session.is_none())
            .map(|document| document.root().to_path_buf())
            .or_else(|| paths::user().ok().map(paths::UserPaths::projects));
        sdl3::dialog::show_open_folder_dialog(
            start,
            false,
            window,
            Box::new(move |result, _filter| {
                let _sent = sender.send((super::DialogPurpose::Project(new.clone()), result));
            }),
        );
        self.dialog_open = true;
    }

    pub(super) fn library(&self, materials: bool) -> std::rc::Rc<[String]> {
        let choices = self.browser.choices(if materials {
            super::browser::ChoiceKind::Materials
        } else {
            super::browser::ChoiceKind::Models
        });
        if matches!(
            self.popup,
            Some(Popup::Library {
                wall_side: Some(_),
                materials: _,
                page: _
            })
        ) {
            return choices
                .iter()
                .filter(|id| {
                    self.catalog
                        .get(id)
                        .is_some_and(|entry| entry.surface.as_deref() == Some("wall"))
                })
                .cloned()
                .collect();
        }
        choices
    }

    fn confirm_action(&mut self, action: Action) -> Result<(), String> {
        if let Some(Popup::Unsaved(next)) = &self.popup {
            let pending = next.clone();
            if let Pending::New(path, level) = &pending {
                level.check_folder(&self.new_project_parent(path)?)?;
            }
            if action == Action::ConfirmSave {
                if self.package_session.is_some() {
                    return self.update_package(Some(pending));
                }
                self.save()?;
            }
            self.popup = None;
            self.perform(pending);
        }
        Ok(())
    }

    fn contextual_action(&mut self, action: Action, window: &Window) -> Result<bool, String> {
        Ok(self.game_mode_action(action)?
            || self.sign_action(action)?
            || self.reuse_action(action)?
            || self.lighting_action(action)?
            || self.focus_action(action)?
            || self.flicker_action(action)?
            || self.template_action(action)?
            || self.behavior_action(action)?
            || self.cinematic_action(action)?
            || self.stair_action(action)?
            || self.elevator_action(action)?
            || self.escalator_action(action)?
            || self.authoring_action(action)?
            || self.project_action(action, window)?
            || self.script_action(action)?
            || self.navigation_action(action)?
            || self.build_action(action)?
            || self.geometry_action(action)?
            || self.safety_action(action)?
            || self.component_action(action)?
            || self.transform_action(action)?
            || self.duct_action(action)?
            || self.selection_ui_action(action)?
            || self.gameplay_action(action)?)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only dock presentation and its explicit selection command belong here."
    )]
    fn dock_action(&mut self, action: Action) -> Result<bool, String> {
        use ui::dock::{Catalog, Tab};
        match action {
            Action::DockTab(tab) => {
                self.dock.tab = tab;
                self.dock.catalog = match tab {
                    Tab::Build => Catalog::Materials,
                    Tab::Assets => Catalog::Models,
                    Tab::Lighting => Catalog::Fixtures,
                };
                self.dock.page = 0;
                self.dock.search = false;
                self.browser.query.clear();
                self.navigation.visible = false;
            }
            Action::DockCatalog(catalog) => {
                self.dock.catalog = catalog;
                self.dock.page = 0;
                self.dock.search = false;
                self.browser.query.clear();
            }
            Action::Advanced => {
                self.dock.advanced = !self.dock.advanced;
                self.dock.search = false;
            }
            Action::BrowserSearch => self.dock.search = true,
            Action::DockChoose(index) if self.popup.is_none() => self.choose_catalog_tile(index)?,
            Action::ChooseAsset(index) if self.popup.is_some() => {
                self.choose_catalog_tile(index)?;
            }
            Action::Asset(operation) => self.perform_asset_action(operation)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn activate(&mut self, action: Action, window: &Window) -> Result<(), String> {
        if self.runtime_active() || self.runtime_preparing() {
            if matches!(action, Action::Stop | Action::Cancel) {
                self.stop_runtime();
                return Ok(());
            }
            if !matches!(action, Action::Capture | Action::New | Action::Open) {
                return Err("Return to editing before changing the scene.".into());
            }
        }
        if self.dock_action(action)? {
            return Ok(());
        }
        self.play_floor_pick = false;
        if matches!(
            action,
            Action::Nudge(_, _)
                | Action::Field(_)
                | Action::Transform
                | Action::Duct(_)
                | Action::Delete
                | Action::Duplicate
                | Action::Materials
                | Action::WallSideMaterials(_)
                | Action::ResetWallSideMaterial
                | Action::Gameplay
                | Action::Components(_)
                | Action::GameSetting(_)
                | Action::GamePick(_)
                | Action::ToggleLightMount
                | Action::MountSurface
        ) && self.selected.is_some_and(|id| !self.editable(id))
        {
            return Err(
                "Selection is locked or hidden. Show and unlock it in Layers before editing."
                    .into(),
            );
        }
        let fixture_options = matches!(
            (action, self.selected),
            (Action::Gameplay, Some(ObjectId::Light(_)))
        );
        if self.placement.is_some()
            && !fixture_options
            && !matches!(
                action,
                Action::ChainWalls
                    | Action::ApplyPlacement
                    | Action::CancelPlacement
                    | Action::Play
                    | Action::PlayCamera
                    | Action::Snap
                    | Action::Step
                    | Action::Grid
                    | Action::Assets
                    | Action::Materials
                    | Action::WallSideMaterials(_)
                    | Action::DoorAssets
                    | Action::GamePick(super::gameplay_actions::GameplayChoice::Fixture)
                    | Action::ResetWallSideMaterial
                    | Action::BrowserSearch
                    | Action::BrowserTheme
                    | Action::ThumbnailSize
                    | Action::MaterialTarget
                    | Action::Page(_)
                    | Action::Workspace
                    | Action::Help
                    | Action::OperationDetails
                    | Action::OperationPage(_)
                    | Action::OperationFocus(_)
                    | Action::OperationDismiss
                    | Action::SceneSearch
                    | Action::ScenePage(_)
                    | Action::Layers
                    | Action::Mode
                    | Action::ClosePopup
                    | Action::ConfirmCancel
            )
        {
            self.cancel_placement();
        }
        if matches!(self.popup, Some(Popup::Workspace)) && action != Action::Workspace {
            self.popup = None;
        }
        if self.contextual_action(action, window)? {
            if self.browser_page().is_some() && self.popup.is_some() {
                self.dock.search = true;
            }
            return Ok(());
        }
        if !self.global_action(action)? {
            return Err("Unhandled editor command".into());
        }
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Global commands return unrelated contextual commands to the application dispatcher."
    )]
    fn global_action(&mut self, action: Action) -> Result<bool, String> {
        match action {
            Action::Place(tool) => self.start_placement(tool)?,
            Action::ApplyPlacement => self.apply_path_placement()?,
            Action::CancelPlacement => self.discard_placement(),
            Action::ChainWalls => {
                if let Some(p) = &mut self.placement {
                    p.chain = !p.chain;
                }
            }
            Action::ThumbnailSize => {
                self.browser.compact = !self.browser.compact;
                self.reset_browser_page();
            }
            Action::BakeStatus => self.check_bakes()?,
            Action::BakeLevel(index) => self.build_bake_row(index)?,
            Action::BakeCancel => self.bakes.invalidate(),
            Action::ToggleGpuLightingBakes => self.bake_preferences.toggle()?,
            Action::New => {
                self.stop_runtime();
                if self.compile.is_some() || self.play.is_some() {
                    return Err("Finish the build or play session before creating a map.".into());
                }
                self.open_project_field(super::projects::Field::NewMap);
            }
            Action::Open => self.request(Pending::Open),
            Action::Save => {
                if self.package_session.is_some() {
                    self.update_package(None)?;
                } else {
                    self.save()?;
                }
            }
            Action::Capture => self.request_capture(),
            Action::Workspace => self.popup = Some(Popup::Workspace),
            Action::Help => self.popup = Some(Popup::Help),
            Action::OperationDetails => self.open_operation_details(),
            Action::OperationPage(forward) => self.operation_page(forward),
            Action::OperationFocus(index) => self.focus_bake_sample(index),
            Action::OperationDismiss => self.dismiss_operation_details(),
            Action::Undo | Action::Redo => self.history_action(action == Action::Redo),
            Action::Add(kind) => self.add_safely(kind)?,
            Action::OpenPhysicsProp => self.open_physics_prop()?,
            Action::PlacePhysicsProp => self.place_physics_prop()?,
            Action::TogglePhysicsPropLock
            | Action::TogglePhysicsPropPickup
            | Action::TogglePhysicsPropNpcOnly => {
                if let Some(Popup::PhysicsProp {
                    options,
                    pickup_available,
                    model: _,
                }) = &mut self.popup
                {
                    match action {
                        Action::TogglePhysicsPropLock if !options.npc_only_movement => {
                            options.locked = !options.locked;
                        }
                        Action::TogglePhysicsPropPickup if *pickup_available => {
                            options.allow_pickup = !options.allow_pickup;
                        }
                        Action::TogglePhysicsPropNpcOnly if !options.locked => {
                            options.npc_only_movement = !options.npc_only_movement;
                        }
                        _ => {}
                    }
                }
            }
            Action::Delete | Action::Duplicate => {
                self.selection_action(action == Action::Duplicate)?;
            }
            Action::Focus | Action::Grid | Action::Mode | Action::Snap | Action::Step => {
                self.view_action(action);
            }
            Action::Nudge(field, positive) => self.nudge(field, positive)?,
            Action::DoorAssets => {
                self.browser.popup_choice = None;
                self.browser.query.clear();
                self.popup = Some(Popup::DoorAssets);
            }
            Action::MaterialTarget => {
                let surface = if self.popup.is_some() {
                    &mut self.browser.room_surface
                } else {
                    &mut self.dock.room_surface
                };
                *surface = surface.toggle();
            }
            Action::BrowserTheme => self.browser_theme(),
            Action::ResetWallSideMaterial => self.assign_wall_side_material(None)?,
            Action::Page(forward) => self.page_library(forward),
            Action::ClosePopup | Action::ConfirmCancel => self.close_popup(),
            Action::ConfirmSave | Action::ConfirmDiscard => self.confirm_action(action)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn open_physics_prop(&mut self) -> Result<(), String> {
        if self.document.is_none() {
            return Err("Open a project first".into());
        }
        let model = self.chosen_prop();
        let options = super::document::physics_placement::defaults(&self.catalog, model)?;
        self.popup = Some(Popup::PhysicsProp {
            model: model.to_owned(),
            pickup_available: options.allow_pickup,
            options,
        });
        Ok(())
    }

    fn place_physics_prop(&mut self) -> Result<(), String> {
        let Some(Popup::PhysicsProp {
            model,
            options,
            pickup_available: _,
        }) = &self.popup
        else {
            return Err("Open the Physics Prop placement sheet first".into());
        };
        let mut position = self.viewport.target();
        position[1] = 0.0;
        if self.view.snap {
            position = position.map(|value| (value / self.step).round() * self.step);
        }
        let document = self.document.as_mut().ok_or("Open a project first")?;
        let placed = document.add_physics_prop(position, model, &self.catalog, *options)?;
        self.selected = Some(placed);
        self.popup = None;
        self.status = "Added Physics Prop. Cmd/Ctrl Z to undo.".into();
        self.changed();
        Ok(())
    }

    fn add_safely(&mut self, kind: ObjectKind) -> Result<(), String> {
        if kind == ObjectKind::Prop {
            let model = self.chosen_prop().to_owned();
            return self.place_catalog_prop(&model);
        }
        match kind {
            ObjectKind::Wall => return self.start_placement(super::construction::Tool::Wall),
            ObjectKind::Door => return self.start_placement(super::construction::Tool::Door),
            ObjectKind::Light => return self.start_placement(super::construction::Tool::Light),
            ObjectKind::Room
            | ObjectKind::Prop
            | ObjectKind::Ramp
            | ObjectKind::FloorRegion
            | ObjectKind::Audio
            | ObjectKind::Entity
            | ObjectKind::Trigger
            | ObjectKind::FogRegion
            | ObjectKind::GroundFog
            | ObjectKind::SpawnPoint => {}
        }
        if kind == ObjectKind::Room {
            return self.start_room();
        }
        if kind == ObjectKind::Ramp {
            let _opened = self.authoring_action(Action::Author(
                super::authoring::Command::Open(super::authoring::Tool::Ramp),
            ))?;
            let _created = self.authoring_action(Action::Author(super::authoring::Command::New))?;
            return Ok(());
        }
        if let Err(error) = self.add_object(kind, None) {
            self.selected = None;
            self.viewport.select(None);
            self.popup = None;
            return Err(format!(
                "Add refused: {error}. Selection cleared; existing objects are unchanged."
            ));
        }
        Ok(())
    }

    pub(super) fn open_number(&mut self, field: usize) -> Result<(), String> {
        let value = self.field(field)?;
        self.popup = Some(Popup::number(field, value.to_string()));
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only build and play commands belong to this handler."
    )]
    fn build_action(&mut self, action: Action) -> Result<bool, String> {
        match action {
            Action::Build => {
                self.pending_play = None;
                self.play_floor_pick = false;
                if self.package_session.is_some() {
                    self.update_package(None)?;
                } else {
                    self.start_build(false)?;
                }
            }
            Action::Play => {
                self.play_floor_pick = false;
                self.start_play(None)?;
            }
            Action::PlayOptions => {
                if self.compile.is_some() || self.play.is_some() {
                    return Err("A build or player is already running".into());
                }
                self.play_floor_pick = false;
                self.popup = Some(Popup::PlayOptions);
            }
            Action::PlayCamera => self.play_camera()?,
            Action::PlayFloor => {
                if self.compile.is_some() || self.play.is_some() {
                    return Err("A build or player is already running".into());
                }
                self.popup = None;
                self.play_floor_pick = true;
                self.navigation.pick_goal = None;
                self.viewport.cancel_navigation();
                self.status =
                    "Play here: click a visible floor. Esc cancels; saved spawn stays unchanged."
                        .into();
            }
            Action::Cancel => {
                self.pending_play = None;
                self.play_floor_pick = false;
                if let Some(job) = &mut self.compile {
                    job.cancel();
                    self.status = "Cancelling safely...".into();
                }
            }
            Action::Stop => {
                if let Some(job) = &mut self.play {
                    job.stop();
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only viewport controls reach this contextual handler."
    )]
    fn view_action(&mut self, action: Action) {
        match action {
            Action::Focus => {
                if self.selected.is_some() {
                    self.viewport.frame_selected();
                } else {
                    self.viewport.frame_all();
                }
            }
            Action::Grid => self.view.grid = !self.view.grid,
            Action::Mode => {
                self.view.simple = !self.view.simple;
                self.status = if self.view.simple {
                    "Basic workspace. Placement forms use guided defaults."
                } else {
                    "Advanced workspace. Placement forms expose precision fields."
                }
                .into();
            }
            Action::Snap => self.view.snap = !self.view.snap,
            Action::Step => {
                self.step = if self.step < 0.2 {
                    0.25
                } else if self.step < 0.4 {
                    0.5
                } else if self.step < 0.8 {
                    1.0
                } else {
                    0.1
                }
            }
            _ => {}
        }
    }

    fn history_action(&mut self, redo: bool) {
        self.focus.isolated = None;
        let reviewing = self.safety_report.is_some();
        if let Some(document) = &mut self.document {
            let changed = if redo {
                document.redo()
            } else {
                document.undo()
            };
            self.selected = None;
            self.changed();
            self.status = if changed {
                if redo {
                    "Redo applied."
                } else {
                    "Undo applied."
                }
            } else {
                "No history step available."
            }
            .into();
            if reviewing {
                let result = self.start_safety();
                self.report(result);
            }
        }
    }

    fn selection_action(&mut self, duplicate: bool) -> Result<(), String> {
        self.focus.isolated = None;
        let id = self.selected.ok_or("Select an object first")?;
        let document = self.document.as_mut().ok_or("Open a project first")?;
        self.selected = if duplicate {
            Some(document.duplicate(id)?)
        } else {
            document.delete(id)?;
            None
        };
        self.changed();
        Ok(())
    }

    pub(super) fn request_capture(&mut self) {
        if let Some(capture) = &mut self.capture {
            capture.pending = true;
        } else {
            self.status = "Launch with --capture-dir DIR to enable F12 captures.".into();
        }
    }

    fn nudge(&mut self, field: usize, positive: bool) -> Result<(), String> {
        let value = self.field(field)?;
        let amount = if matches!(field, 6 | 11 | 12) {
            if matches!(self.selected, Some(super::document::ObjectId::Prop(_))) {
                15.0
            } else {
                90.0
            }
        } else {
            self.step
        };
        self.apply_field(field, value + if positive { amount } else { -amount })?;

        Ok(())
    }

    fn add_object(&mut self, kind: ObjectKind, asset: Option<&str>) -> Result<(), String> {
        if !matches!(
            kind,
            ObjectKind::Room
                | ObjectKind::Wall
                | ObjectKind::Prop
                | ObjectKind::Ramp
                | ObjectKind::FloorRegion
        ) {
            return self.add_gameplay(kind);
        }
        let mut target = self.viewport.target();
        target[1] = match kind {
            ObjectKind::Prop | ObjectKind::Ramp => 0.0,
            ObjectKind::FloorRegion => -1.25,
            ObjectKind::Light
            | ObjectKind::Audio
            | ObjectKind::Entity
            | ObjectKind::Door
            | ObjectKind::Trigger
            | ObjectKind::FogRegion
            | ObjectKind::GroundFog
            | ObjectKind::SpawnPoint
            | ObjectKind::Room
            | ObjectKind::Wall => self
                .document
                .as_ref()
                .and_then(|doc| {
                    crate::engine::level::LevelSurfaces::new(doc.level())
                        .floor_y_at(target[0], target[2])
                })
                .unwrap_or(0.0),
        };
        let position = target.map(|v| {
            if self.view.snap {
                (v / self.step).round() * self.step
            } else {
                v
            }
        });
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        let (selected, mount_error) = if let Some(model) = asset.filter(|_| self.view.snap) {
            doc.add_snapped_prop(position, model, &self.catalog, self.step)?
        } else {
            (
                doc.add_with_catalog(kind, position, asset, &self.catalog)?,
                None,
            )
        };
        self.selected = Some(selected);
        let label = match kind {
            ObjectKind::Room => "room",
            ObjectKind::Wall => "wall",
            ObjectKind::Prop => "prop",
            ObjectKind::Ramp => "ramp",
            ObjectKind::FloorRegion => "recess / basin",
            ObjectKind::Light
            | ObjectKind::Audio
            | ObjectKind::Entity
            | ObjectKind::Door
            | ObjectKind::Trigger
            | ObjectKind::FogRegion
            | ObjectKind::GroundFog
            | ObjectKind::SpawnPoint => "gameplay object",
        };
        self.status = format!("Added {label}. Click values or use +/- to transform.");
        if let Some(error) = mount_error {
            self.status = format!("Added {label}; adjust its mount: {error}");
        }
        self.popup = None;
        self.changed();

        Ok(())
    }

    pub(super) fn place_catalog_prop(&mut self, id: &str) -> Result<(), String> {
        match id {
            crate::engine::electrical_panel::MODEL => return self.start_electrical_panel(),
            crate::engine::escalator::MODEL => return self.start_escalator(false),
            _ => {}
        }
        self.add_object(ObjectKind::Prop, Some(id))?;
        if crate::engine::animated_door::preset(id).is_some() {
            self.status = if id == "mall:security_shutter" {
                "Placed interactive security shutter. Fit its full frame and leave the overhead housing clear."
            } else {
                "Placed interactive exit door. Fit its 160 mm host opening; inspect Details and Test."
            }
            .into();
        }
        Ok(())
    }

    pub(super) fn assign_wall_side_material(
        &mut self,
        material: Option<&str>,
    ) -> Result<(), String> {
        if self.placement.is_some() || self.escalator.is_some() || self.elevators.mode.is_some() {
            return Err("Finish or cancel placement".into());
        }
        let Some(Popup::Library {
            wall_side: Some((index, side)),
            materials: _,
            page: _,
        }) = self.popup
        else {
            return Err("Open a specific wall side first".into());
        };
        let id = ObjectId::Wall(index);
        if self.selected != Some(id) || !self.editable(id) {
            return Err("The wall selection changed or is locked or hidden".into());
        }
        let document = self.document.as_mut().ok_or("Open a project first")?;
        if document.set_wall_side_material(index, side, material)? {
            self.changed();
        }
        let name = material.unwrap_or("wall default");
        self.status = format!("{} face uses {name}.", side.label());
        self.popup = None;
        Ok(())
    }

    fn page_trim_finish(&mut self, forward: bool) -> bool {
        if !matches!(self.popup, Some(Popup::TrimFinish { draft: _, page: _ })) {
            return false;
        }
        let count = self.trim_choices().len();
        if let Some(Popup::TrimFinish { page, draft: _ }) = &mut self.popup {
            *page = if forward {
                page.saturating_add(1).min(
                    count
                        .saturating_sub(1)
                        .checked_div(super::authoring::TRIM_FINISH_PAGE_SIZE)
                        .unwrap_or(0),
                )
            } else {
                page.saturating_sub(1)
            };
        }
        true
    }

    pub(super) fn page_library(&mut self, forward: bool) {
        if self.page_trim_finish(forward) {
            return;
        }
        if self.popup.is_none() {
            let count = self.browser_page().map_or(0, |(ids, _)| ids.len());
            self.dock.page = if forward {
                self.dock.page.saturating_add(1).min(
                    count
                        .saturating_sub(1)
                        .checked_div(self.browser_page_size())
                        .unwrap_or(0),
                )
            } else {
                self.dock.page.saturating_sub(1)
            };
            return;
        }
        if matches!(self.popup, Some(Popup::Bakes)) {
            self.bakes.page = if forward {
                self.bakes
                    .page
                    .saturating_add(1)
                    .min(self.bakes.rows.len().saturating_sub(1) / 4)
            } else {
                self.bakes.page.saturating_sub(1)
            };
            return;
        }
        if let Some(Popup::ScriptHandlers {
            path: _,
            names,
            page,
        }) = &mut self.popup
        {
            *page = if forward {
                page.saturating_add(1)
                    .min(names.len().saturating_sub(1) / 20)
            } else {
                page.saturating_sub(1)
            };
            return;
        }
        if let Some(Popup::GameplayChoices { choice, page }) = self.popup {
            let count = self.gameplay_choices(choice).len();
            self.popup = Some(Popup::GameplayChoices {
                choice,
                page: if forward {
                    page.saturating_add(1).min(
                        count
                            .saturating_sub(1)
                            .checked_div(
                                if matches!(
                                    choice,
                                    super::gameplay_actions::GameplayChoice::Fixture
                                        | super::gameplay_actions::GameplayChoice::EntityModel
                                ) {
                                    self.browser_page_size()
                                } else {
                                    10
                                },
                            )
                            .unwrap_or(0),
                    )
                } else {
                    page.saturating_sub(1)
                },
            });
            return;
        }
        let count = if let Some(Popup::Library {
            materials,
            page: _,
            wall_side: _,
        }) = self.popup
        {
            self.library(materials).len()
        } else {
            0
        };
        let page_size = self.browser_page_size();
        if let Some(Popup::Library {
            page,
            materials: _,
            wall_side: _,
        }) = &mut self.popup
        {
            *page = if forward {
                page.saturating_add(1)
                    .min(count.saturating_sub(1).checked_div(page_size).unwrap_or(0))
            } else {
                page.saturating_sub(1)
            };
        }
    }

    pub(super) fn start_build(&mut self, play: bool) -> Result<(), String> {
        if self.compile.is_some()
            || self.play.is_some()
            || self.runtime_active()
            || self.runtime_preparing()
        {
            return Err("Stop the current test or build before starting Build Map".into());
        }
        let kind = if play {
            OperationKind::Export
        } else {
            OperationKind::FinalBuild
        };
        self.save_for(kind)?;
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let job = if play {
            let output = doc.root().join(format!("{}.placesmap", doc.manifest().id));
            CompileJob::export_project(
                &self.tools,
                doc.root(),
                &output,
                None,
                self.bake_preferences,
            )
        } else {
            CompileJob::start_with_preferences(
                &self.tools,
                doc.project(),
                doc.level_id(),
                Some(self.bake_preferences),
            )
        };
        self.compile = Some(self.track_compiler_start(kind, job)?);

        self.status = "Compiling saved source...".into();

        Ok(())
    }

    pub(super) fn field_label(&self, field: usize) -> &'static str {
        match field {
            super::escalators::LENGTH_FIELD => "Escalator length including plates (m)",
            super::document::wall_edit::SPLIT_FIELD => "Wall split world coordinate (m)",
            CHIMNEY_HEIGHT_FIELD => "Chimney top above hood underside (local m)",
            20..=23 => "Room edge displacement (m)",
            11 => "Pitch (degrees)",
            12 => "Roll (degrees)",
            100.. => super::gameplay_actions::number_setting(field)
                .map_or("Gameplay property", |(_, name)| name),
            7 => "Opening X (m)",
            8 => "Opening Z (m)",
            9 => "Opening width (m)",
            10 => "Opening depth (m)",
            0 => "X (m)",
            1 if matches!(self.selected, Some(ObjectId::Prop(_))) => "Y relative to room floor (m)",
            1 if matches!(
                self.selected,
                Some(
                    super::document::ObjectId::Ramp(_) | super::document::ObjectId::FloorRegion(_)
                )
            ) =>
            {
                "Offset from room base (m)"
            }
            1 => "Y (m)",
            2 => "Z (m)",
            3 if matches!(self.selected, Some(ObjectId::Prop(_))) => "Uniform scale",
            3 if matches!(self.selected, Some(ObjectId::Pillar(_))) => "Diameter (m)",
            3 => "Width (m)",
            4 if matches!(self.selected, Some(super::document::ObjectId::Ramp(_))) => {
                "Signed ramp rise (m)"
            }
            4 => "Height (m)",
            5 if matches!(self.selected, Some(ObjectId::Door(_))) => "Door thickness (m)",
            5 => "Depth (m)",
            6 if matches!(self.selected, Some(ObjectId::Decal(_))) => "In-plane spin (degrees)",
            6 if matches!(self.selected, Some(ObjectId::Ramp(_))) => "Turn (degrees)",
            6 => "Yaw (degrees)",
            _ => "Transform value",
        }
    }

    pub(super) fn field(&self, field: usize) -> Result<f32, String> {
        if field == CHIMNEY_HEIGHT_FIELD {
            let (_, duct) = self.selected_hood()?;
            return Ok(duct.height());
        }
        if field == super::document::wall_edit::SPLIT_FIELD {
            let wall = self.selected_wall_for_split()?;
            let (x, z) = wall.length_origin();
            let origin = match wall.axis() {
                crate::engine::level::WallAxis::X => x,
                crate::engine::level::WallAxis::Z => z,
            };
            return Ok(wall.length().mul_add(0.5, origin));
        }
        if (20..=23).contains(&field) {
            return Ok(0.0);
        }
        if field >= 100 {
            return self.gameplay_number(field);
        }
        if (7..=10).contains(&field) {
            return self
                .opening_rect
                .as_ref()
                .and_then(|rect| rect.get(field.saturating_sub(7)))
                .copied()
                .ok_or_else(|| "Open room shape tools first".into());
        }
        let transform = self
            .document
            .as_ref()
            .ok_or("Open a project first")?
            .transform(self.selected.ok_or("Select an object")?)?;
        match field {
            0..=2 => transform.position.get(field).copied(),
            3..=5 => transform.size.get(field.saturating_sub(3)).copied(),
            6 => Some(transform.yaw_degrees),
            11 => Some(transform.pitch_degrees),
            12 => Some(transform.roll_degrees),
            _ => None,
        }
        .ok_or_else(|| "Unknown transform field".into())
    }

    fn selected_hood(
        &self,
    ) -> Result<
        (
            super::document::ObjectId,
            crate::engine::props::extractor_hood::Duct,
        ),
        String,
    > {
        let Some(id @ super::document::ObjectId::Prop(index)) = self.selected else {
            return Err("Select a Home Extractor Hood first".into());
        };
        let duct = self
            .document
            .as_ref()
            .and_then(|doc| doc.level().props.get(index))
            .and_then(crate::engine::props::extractor_hood::duct)
            .ok_or("Select a Home Extractor Hood first")?;
        Ok((id, duct))
    }

    fn set_chimney_height(&mut self, value: f32) -> Result<(), String> {
        let (id, _) = self.selected_hood()?;
        if !self.editable(id) {
            return Err("Unlock and show the hood first".into());
        }
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let expected = doc.raw().clone();
        let mut candidate = expected.clone();
        let object = super::document::objects::object_mut(&mut candidate, id)?;
        drop(object.insert("chimney_height".into(), serde_json::Value::from(value)));
        self.check_focused_edit(&candidate)?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .apply_authoring_edit(&expected, candidate)?;
        self.changed();
        self.status = "Chimney height updated. Cmd/Ctrl Z to undo.".into();
        Ok(())
    }

    fn selected_wall_for_split(&self) -> Result<&crate::engine::level::WallDef, String> {
        let Some(super::document::ObjectId::Wall(index)) = self.selected else {
            return Err("Select a wall first".into());
        };
        self.document
            .as_ref()
            .and_then(|doc| doc.level().walls.get(index))
            .ok_or_else(|| "Select a wall first".into())
    }

    fn split_wall(&mut self, coordinate: f32) -> Result<(), String> {
        let Some(id @ super::document::ObjectId::Wall(index)) = self.selected else {
            return Err("Select a wall first".into());
        };
        if !self.editable(id) {
            return Err("Unlock and show the wall first".into());
        }
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let expected = doc.raw().clone();
        let (candidate, far) = doc.wall_split_candidate(index, coordinate)?;
        self.check_focused_edit(&candidate)?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .apply_authoring_edit(&expected, candidate)?;
        self.selected = Some(far);
        self.changed();
        self.status =
            "Wall split in one undo step; the higher-coordinate piece is selected.".into();
        Ok(())
    }

    fn apply_room_edge(
        &mut self,
        edge: super::document::room_resize::Edge,
        value: f32,
    ) -> Result<(), String> {
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let expected = doc.raw().clone();
        let (candidate, _) =
            doc.room_edge_candidate(self.selected.ok_or("Select a room")?, edge, value)?;
        self.check_focused_edit(&candidate)?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .apply_authoring_edit(&expected, candidate)?;
        self.changed();
        self.status = "Room edge applied as one undo step.".into();
        Ok(())
    }

    pub(super) fn apply_field(&mut self, field: usize, mut value: f32) -> Result<(), String> {
        if field == super::document::wall_edit::SPLIT_FIELD {
            return self.split_wall(value);
        }
        if !value.is_finite() {
            return Err("Enter a finite number".into());
        }
        if field == CHIMNEY_HEIGHT_FIELD {
            return self.set_chimney_height(value);
        }
        if field == super::escalators::LENGTH_FIELD {
            return self.set_escalator_length(value);
        }
        if field >= 100 {
            return self.apply_gameplay_number(field, value);
        }
        if let Some(edge) = field
            .checked_sub(20)
            .and_then(|index| super::document::room_resize::Edge::ALL.get(index))
            .copied()
        {
            return self.apply_room_edge(edge, value);
        }
        if self.view.snap && field < 6 {
            value = (value / self.step).round() * self.step;
        }
        if (7..=10).contains(&field) {
            let snapped = if self.view.snap {
                (value / self.step).round() * self.step
            } else {
                value
            };
            if field >= 9 && snapped <= 0.0 {
                return Err("Opening width and depth must be positive".into());
            }
            *self
                .opening_rect
                .as_mut()
                .and_then(|rect| rect.get_mut(field.saturating_sub(7)))
                .ok_or("Open room shape tools first")? = snapped;
            return Ok(());
        }
        let id = self.selected.ok_or("Select an object")?;
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let mut transform = doc.transform(id)?;
        match field {
            0..=2 => {
                *transform
                    .position
                    .get_mut(field)
                    .ok_or("Invalid position axis")? = value;
            }
            3..=5 => {
                *transform
                    .size
                    .get_mut(field.saturating_sub(3))
                    .ok_or("Invalid size axis")? = value;
            }
            6 => transform.yaw_degrees = value,
            11 => transform.pitch_degrees = value,
            12 => transform.roll_degrees = value,
            _ => return Err("Unknown transform field".into()),
        }
        if matches!(id, super::document::ObjectId::Pillar(_)) && matches!(field, 3 | 5) {
            transform.size[0] = value;
            transform.size[2] = value;
        }
        if let super::document::ObjectId::Decal(index) = id
            && doc
                .level()
                .decals
                .get(index)
                .is_some_and(|d| d.material.starts_with("collection:sign_"))
        {
            if field == 3 {
                transform.size[1] = value / 4.0;
            }
            if field == 4 {
                transform.size[0] = value * 4.0;
            }
        }
        if matches!(id, super::document::ObjectId::Prop(_)) && (3..=5).contains(&field) {
            transform.size = [value; 3];
        }
        let expected = doc.raw().clone();
        let (candidate, _) = doc.transform_candidate(id, transform)?;
        self.check_focused_edit(&candidate)?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .apply_authoring_edit(&expected, candidate)?;
        self.changed();
        self.status = "Transform updated. Cmd/Ctrl Z to undo.".into();
        Ok(())
    }

    pub(super) fn poll_jobs(&mut self) {
        if let Some(job) = &mut self.compile {
            if job.cancelling() {
                self.status = "Cancelling at a safe compiler boundary...".into();
            } else if let Some(progress) = job.progress() {
                self.status = format!(
                    "{} / {} {}{}",
                    progress.source,
                    progress.variant,
                    progress.stage,
                    progress.work.as_ref().map_or_else(
                        || " ...".into(),
                        |work| format!(" {}/{} {}", work.completed, work.total, work.unit)
                    )
                );
            }
            if let Some(outcome) = job.poll() {
                let output = job.output().to_path_buf();
                let samples = matches!(outcome, BuildOutcome::Failed(_))
                    .then(|| job.locations())
                    .flatten();
                self.compile = None;
                self.finish_build(outcome, &output);
                if let Some(locations) = samples
                    && let Some(failure) = &mut self.operation_failure
                {
                    failure.locations = Some(locations);
                }
            }
        }
        self.poll_player();
    }

    fn finish_build(&mut self, outcome: BuildOutcome, output: &Path) {
        let project_operation = self.project_operation.take();
        let kind = project_operation.as_ref().map_or_else(
            || {
                if self.pending_play.is_some() {
                    OperationKind::Export
                } else {
                    OperationKind::FinalBuild
                }
            },
            super::projects::Operation::feedback_kind,
        );
        match outcome {
            BuildOutcome::Succeeded(report) => {
                self.clear_operation_failure(kind);
                let lighting = self.bakes.lighting_summary(&report);
                if let Some(operation) = project_operation {
                    let result = self.finish_project_operation(operation, output, &report);
                    if result.is_ok() && !lighting.is_empty() {
                        self.status.insert_str(0, &lighting);
                    }
                    if let Err(error) = &result {
                        self.retain_operation_failure(
                            kind,
                            format!("The compiler reported success. The editor could not finish the operation.\n{error}"),
                        );
                    }
                    self.report(result);
                } else {
                    self.status = format!(
                        "{lighting}Built {} ({} bytes). {}",
                        output.file_name().map_or_else(
                            || output.display().to_string(),
                            |name| name.to_string_lossy().into_owned()
                        ),
                        report.bytes,
                        report.warnings.join("; ")
                    );
                    if let Some(intent) = self.pending_play.take() {
                        let result = self
                            .document
                            .as_ref()
                            .filter(|doc| intent.matches(doc))
                            .ok_or_else(|| {
                                "Play cancelled: the project or level changed during export"
                                    .to_string()
                            })
                            .and_then(|_| {
                                PlayJob::start_at(&self.tools, output, &intent.level, intent.pose)
                            });
                        match result {
                            Ok(player) => {
                                self.last_play_trace = Some(player.runtime_trace_path());
                                self.play = Some(player);
                                self.status =
                                    "Importing compiled level; player will open...".into();
                            }
                            Err(error) => self.status = error,
                        }
                    }
                }
            }
            BuildOutcome::Failed(error) => {
                if matches!(project_operation, Some(super::projects::Operation::Export)) {
                    self.remember_export_failure(output, &error);
                }
                self.finish_build_issue(kind, Issue::Failed, output, error);
            }
            BuildOutcome::Unconfirmed { error, cancelling } => {
                let (issue, reason) = if cancelling {
                    (
                        Issue::CancellationUnconfirmed,
                        "The compiler did not confirm cancellation.",
                    )
                } else {
                    (
                        Issue::CompletionUnconfirmed,
                        "The compiler did not confirm completion.",
                    )
                };
                let message =
                    format!("{reason} Check the intended output before retrying.\n{error}");
                if matches!(project_operation, Some(super::projects::Operation::Export)) {
                    self.remember_export_failure(output, &message);
                }
                self.finish_build_issue(kind, issue, output, message);
            }
            BuildOutcome::Cancelled => {
                let saved = if kind.saves_before_compile() {
                    " Saved edits are kept."
                } else {
                    ""
                };
                self.status = format!("{} cancelled.{saved}", kind.label());
            }
        }
        self.pending_play = None;
    }

    fn finish_build_issue(
        &mut self,
        kind: OperationKind,
        issue: Issue,
        output: &Path,
        error: String,
    ) {
        crate::engine::logging::warn(&error);
        self.status = format!("{} {}.", kind.label(), issue.label());
        let message = if kind.publishes_package() {
            format!(
                "{error}\nPackage destination\n{}\nSource saves completed before compilation.",
                output.display()
            )
        } else if kind.saves_before_compile() {
            format!("{error}\nSource saves completed before compilation.")
        } else {
            error
        };
        self.retain_operation_issue(kind, issue, message);
    }

    fn poll_player(&mut self) {
        if let Some(job) = &mut self.play {
            let polled_play = job.poll();
            let messages: String = job
                .diagnostics()
                .lines()
                .skip_while(|line| !line.contains("[luau]"))
                .take(32)
                .collect::<Vec<_>>()
                .join("\n");
            if !messages.is_empty() {
                self.script_feedback = messages.chars().take(4096).collect();
            }
            if let Some(outcome) = polled_play {
                self.status = match outcome {
                    PlayOutcome::Returned => "Returned to editing.".into(),
                    PlayOutcome::Stopped => "Play stopped. Editor work retained.".into(),
                    PlayOutcome::Failed(error) => format!("Play failed: {error}"),
                };
                self.play = None;
            }
        }
    }
}

pub(super) const CHIMNEY_HEIGHT_FIELD: usize = 26;

fn draw_numeric_hint(v: &mut Vec<crate::engine::render::Vertex>) {
    ui::text(
        v,
        "Position and size use the current snap step.",
        140.0,
        130.0,
        ui::INK,
        65,
    );
}
