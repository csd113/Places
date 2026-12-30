//! Editor commands; each document mutation enters the same undo history.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::engine::paths;
use sdl3::video::Window;

use super::App;
use super::document::{
    Document, ObjectId, ObjectKind,
    wall_edit::{DoorwayPlacement, DoorwayTarget, WallSide},
};
use super::operation_feedback::{self, Issue, Kind as OperationKind};
use super::process::{BuildOutcome, CompileJob, PlayOutcome};
use super::ui::{self, Action, Hit, Paint};
use crate::engine::level::{OpeningShape, WallAxis, WallDef};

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
    BuildStatus,
    Elevators,
    Authoring(super::authoring::Section),
    Logic(Box<super::logic::Draft>),
    PropHunt(Box<super::prop_hunt::Panel>),
    Spawns(Box<super::spawns::Draft>),
    ScriptScope(Box<super::scripting::Scope>),
    Physical(Box<super::physical::Draft>),
    AuthoringForm(Box<super::authoring::Draft>),
    TrimFinish {
        draft: Box<super::authoring::Draft>,
        page: usize,
    },
    SceneSearch(String),
    Transform(Box<super::transform::Draft>),
    Mount(Box<super::mounting::Draft>),
    Duct(Box<super::ducts::Draft>),
    Reuse(Box<super::reuse::Draft>),
    Project,
    ProjectMembers(super::projects::Picker),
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
        target: super::scripting::BindingTarget,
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
        wall_side: Option<(ObjectId, WallSide)>,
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
        page: ui::components::Page,
    },
    HordeSpawnWindows {
        spawn: Option<usize>,
        page: usize,
    },
    ComponentText {
        field: super::document::components::Field,
        value: String,
        page: ui::components::Page,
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

    pub fn draw(&self, app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
        hits.clear();
        self.draw_modal(app, v, hits);
    }

    fn draw_standard_panel(&self, app: &App, v: &mut Paint<'_>) {
        ui::dim_window(app, v, 0.6);
        let panel = if matches!(self, Self::PlayOptions) {
            super::play_here::PANEL
        } else if matches!(self, Self::Create | Self::Arches) {
            [130.0, 65.0, 260.0, 184.0]
        } else {
            [130.0, 65.0, 260.0, 146.0]
        };
        ui::rect(v, panel, [0.105, 0.14, 0.185, 1.0]);
    }

    const fn uses_standard_panel(&self) -> bool {
        matches!(
            self,
            Self::Workspace
                | Self::Help
                | Self::Open
                | Self::PlayOptions
                | Self::WallSigns
                | Self::Layers
                | Self::SceneSearch(_)
                | Self::Create
                | Self::Shape
                | Self::Geometry
                | Self::Arches
                | Self::Unsaved(_)
                | Self::DoorAssets
                | Self::PhysicsProp {
                    model: _,
                    options: _,
                    pickup_available: _
                }
                | Self::Gameplay { page: _ }
                | Self::GameplayActions
                | Self::Components { page: _ }
                | Self::HordeSpawnWindows { spawn: _, page: _ }
                | Self::ComponentText {
                    field: _,
                    value: _,
                    page: _,
                    error: _
                }
                | Self::GameplayChoices { choice: _, page: _ }
                | Self::Number {
                    value: _,
                    field: _,
                    touched: _,
                    error: _
                }
                | Self::Library {
                    materials: _,
                    page: _,
                    wall_side: _
                }
        )
    }

    fn draw_modal(&self, app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
        if self.uses_standard_panel() {
            self.draw_standard_panel(app, v);
        }
        match self {
            Self::Lighting => super::lighting::draw(app, v, hits),
            Self::Flicker => super::flicker::draw(app, v, hits),
            Self::Template => super::templates::draw(app, v, hits),
            Self::Cinematics => super::cinematics::draw(app, v, hits),
            Self::Behavior => super::behavior::draw(app, v, hits),
            Self::BuildStatus => super::build_status::draw(app, v, hits),
            Self::Elevators => super::elevators::draw(app, v, hits),
            Self::Authoring(_) | Self::AuthoringForm(_) => super::authoring::draw(app, v, hits),
            Self::Stairs(wizard) => super::stairs::draw(app, v, hits, wizard),
            Self::TrimFinish { draft, page } => {
                super::authoring::draw_trim_finish(app, draft, *page, v, hits);
            }
            Self::Reuse(draft) => super::reuse::draw(app, draft, v, hits),
            Self::Duct(draft) => super::ducts::draw(draft, v, hits),
            Self::Spawns(draft) => super::spawns::draw(app, draft, v, hits),
            Self::ScriptScope(scope) => super::scripting::draw(scope, v, hits),
            Self::PropHunt(panel) => ui::prop_hunt::draw(app, panel, v, hits),
            Self::Logic(draft) => super::logic::draw(app, draft, v, hits),
            Self::Physical(draft) => super::physical::draw(app, draft, v, hits),
            Self::Mount(draft) => super::mounting::draw(draft, v, hits),
            Self::Transform(draft) => ui::transform_popup(app, draft, v, hits),
            Self::Project
            | Self::ProjectMembers(_)
            | Self::Thumbnail
            | Self::ProjectText {
                field: _,
                value: _,
                error: _,
            } => super::projects::draw(app, v, hits),
            Self::OperationDetails => operation_feedback::draw_details(app, v, hits),
            Self::Scripts
            | Self::ScriptEdit {
                path: _,
                cursor: _,
                scroll: _,
                all: _,
            }
            | Self::ScriptHandlers {
                target: _,
                path: _,
                names: _,
                page: _,
            }
            | Self::ScriptDiagnostics => ui::scripts_popup(app, v, hits),
            Self::Safety { index, preview } => ui::safety_popup(app, v, hits, *index, *preview),
            Self::Workspace => ui::workspace_popup(app, v, hits),
            Self::Help => ui::dock::help(v, hits),
            Self::Open => super::projects::draw_open(v, hits),
            Self::PlayOptions => super::play_here::draw(v, hits),
            Self::WallSigns => super::signs::draw(app, v, hits),
            Self::Layers => super::focus::draw(app, v, hits),
            Self::SceneSearch(value) => super::selection::draw_search(app, v, hits, value),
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
                page,
                error,
            } => {
                ui::components::draw_text(v, hits, *field, value, error.as_deref(), *page);
            }
            Self::GameplayChoices { choice, page } => {
                ui::choices_popup(app, v, hits, *choice, *page);
            }
            Self::Geometry => ui::geometry_popup(app, v, hits),
            Self::Arches => ui::arches_popup(app, v, hits),
            Self::Shape => ui::shape_popup(app, v, hits),
            Self::Unsaved(_) => draw_unsaved_prompt(v, hits),
            Self::Number {
                value,
                field,
                touched: _,
                error,
            } => draw_number(app, v, hits, value, *field, error.as_deref()),
            Self::DoorAssets => ui::library::draw_grid(app, v, hits, &app.door_choices(), 0, None),
            Self::Library {
                materials,
                page,
                wall_side: _,
            } => ui::library_popup(app, v, hits, *materials, *page),
        }
    }
}

fn draw_unsaved_prompt(v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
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
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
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
    } else if let Some((_, label, _)) = opening_control(field) {
        ui::text(vertices, label, 140.0, 122.0, ui::ACCENT, 24);
        ui::text(
            vertices,
            "Target a clear span or fit a door to a doorway.",
            140.0,
            134.0,
            ui::INK,
            65,
        );
    } else {
        draw_numeric_hint(vertices);
    }
    ui::popup_button(
        vertices,
        hits,
        [140.0, 187.0, 114.0, 15.0],
        "Cancel",
        Action::NumberCancel,
    );
    ui::popup_button(
        vertices,
        hits,
        [262.0, 187.0, 118.0, 15.0],
        "Apply",
        Action::NumberApply,
    );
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
        self.install_document(document);
        self.viewport.frame_all();
        self.status = format!("Created {name}. Add geometry or props; click values to edit.");
        Ok(())
    }

    pub(super) fn request(&mut self, pending: Pending) {
        self.stop_runtime();
        if let Some(job) = &self.compile {
            if matches!(pending, Pending::Close) {
                job.cancel();
                self.close_after_job = true;
                self.status = "Waiting for publication to finish safely before closing.".into();
            } else {
                self.status =
                    "Wait for the current operation or cancel it before switching projects.".into();
            }
        } else if self.player.is_some() && !matches!(pending, Pending::Close) {
            self.status = "Stop the player in Project before switching projects.".into();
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
                .outside_package_work(&parent)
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
            .filter(|_| self.package_session.is_none())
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
                level.check_folder(&self.outside_package_work(path)?)?;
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

    // Send commands straight to the owning tool. Hidden panels never receive a
    // command just because they were registered before the visible one.
    #[expect(
        clippy::too_many_lines,
        reason = "One exhaustive routing table keeps new commands compiler-checked. Most rows are alternate names for one target."
    )]
    fn route_action(&mut self, action: Action, window: &Window) -> Result<bool, String> {
        match action {
            Action::SaveGameModePreset
            | Action::ApplyGameModePreset(_)
            | Action::SetZombieHorde(_)
            | Action::SetHordeWindow {
                wall: _,
                opening: _,
                exterior: _,
            }
            | Action::SetHordeBoardCount {
                wall: _,
                opening: _,
                count: _,
            }
            | Action::NewGameMode
            | Action::AddHordeRewardSwitch
            | Action::SetHordeReward(_)
            | Action::SelectHordeRewardSwitch(_)
            | Action::HordeSpawnWindows { spawn: _, page: _ }
            | Action::LinkHordeSpawn {
                spawn: _,
                wall: _,
                opening: _,
            }
            | Action::PropHunt(_)
            | Action::RemoveHordeSpawn(_) => self.game_mode_action(action),
            Action::NumberApply | Action::NumberCancel => self.number_action(action),
            Action::Logic(_) => self.logic_action(action),
            Action::Spawns => self.open_spawns(),
            Action::Spawn(command) => self.spawn_action(command),
            Action::Physical(_) => self.physical_action(action),
            Action::Sign(_) => self.sign_action(action),
            Action::Reuse(_) => self.reuse_action(action),
            Action::Lighting(_) => self.lighting_action(action),
            Action::Layers
            | Action::Layer(_)
            | Action::Isolate
            | Action::ShowAll
            | Action::Lock => self.focus_action(action),
            Action::Flicker(_) => self.flicker_action(action),
            Action::Template(_) => self.template_action(action),
            Action::Behavior(_) => self.behavior_action(action),
            Action::Cinematic(_) => self.cinematic_action(action),
            Action::StairWizard
            | Action::StairAddUpper
            | Action::StairFloor(_)
            | Action::StairPreview
            | Action::StairApply => self.stair_action(action),
            Action::Elevator(_) => self.elevator_action(action),
            Action::Escalator(_) => self.escalator_action(action),
            Action::Author(_) | Action::TrimFinish(_) => self.authoring_action(action),
            Action::OpenProjectFolder
            | Action::OpenMapFile
            | Action::OpenMapFolder
            | Action::Thumbnail
            | Action::ThumbnailChoose
            | Action::ThumbnailRemove
            | Action::MapSaving
            | Action::MapCrosshair
            | Action::Project
            | Action::ProjectField(_)
            | Action::ProjectInput
            | Action::ProjectApply
            | Action::ProjectEntry
            | Action::ProjectMenuEntryOnly
            | Action::ProjectMembers
            | Action::ProjectFilter
            | Action::ProjectPage(_)
            | Action::ProjectSelect(_)
            | Action::ProjectCheck => self.project_action(action, window),
            Action::ScriptPage(forward) => {
                self.page_scripts(forward);
                Ok(true)
            }
            Action::Scripts
            | Action::ScriptScope(_)
            | Action::ScriptNew
            | Action::ScriptOpen(_)
            | Action::ScriptDiagnostics
            | Action::ScriptCheck
            | Action::ScriptLink
            | Action::ScriptHandler(_) => self.script_action(action),
            Action::Navigation
            | Action::NavBake
            | Action::CancelNavigation
            | Action::NavAgent(_)
            | Action::NavPick(_)
            | Action::NavUseAgent
            | Action::NavCoverage
            | Action::NavAllFloors
            | Action::NavSlice(_)
            | Action::NavClear => self.navigation_action(action),
            Action::PlayerPick
            | Action::PlayerFace
            | Action::PlayExport
            | Action::ExportFolder
            | Action::Build
            | Action::Play
            | Action::PlayOptions
            | Action::PlayCamera
            | Action::PlayFloor
            | Action::Cancel => self.build_action(action),
            Action::Geometry
            | Action::Arches
            | Action::Shape
            | Action::UpperFloor
            | Action::CutOpening => self.geometry_action(action),
            Action::Safety
            | Action::Finding(_)
            | Action::IgnoreFinding
            | Action::ClearFindingIgnore
            | Action::IgnoredFindings
            | Action::CancelSafety
            | Action::ChooseFix
            | Action::PreviewFix
            | Action::PreviewGroup
            | Action::ApplyFix
            | Action::CancelFix
            | Action::InspectFinding => self.safety_action(action),
            Action::ComponentField(_)
            | Action::ComponentChoose(_)
            | Action::ComponentChoicePage(_)
            | Action::ComponentApply
            | Action::BindingSelect(_)
            | Action::BindingNew
            | Action::BindingRemove
            | Action::ComponentAdd(_)
            | Action::ComponentRemove(_)
            | Action::ComponentVariant(_)
            | Action::CatalogFixedShape
            | Action::AttachedLightAdd
            | Action::AttachedLightRemove(_)
            | Action::StateAdd
            | Action::StateRemove(_)
            | Action::ConditionChoose(_)
            | Action::ConditionRemove(_) => self.component_action(action),
            Action::Transform
            | Action::TransformField(_)
            | Action::TransformEdit
            | Action::TransformPreview
            | Action::TransformApply => self.transform_action(action),
            Action::Duct(_) => self.duct_action(action),
            Action::AddCheckpoint
            | Action::TriggerCheckpoint
            | Action::ToggleFeltlingElf
            | Action::MountSurface
            | Action::MountApply
            | Action::MountTarget(_)
            | Action::ToggleLightMount
            | Action::Create
            | Action::Gameplay
            | Action::GameplayActions
            | Action::GamePick(_)
            | Action::GameChoose(_, _)
            | Action::GameSetting(_)
            | Action::EmitterClock
            | Action::EmitterReset
            | Action::RemoveTriggerStep(_)
            | Action::PreviewQuality
            | Action::EnvironmentPreview => self.gameplay_action(action),
            Action::Select(_)
            | Action::SelectRooms
            | Action::RoomPage(_)
            | Action::PerimeterWalls
            | Action::SceneSearch
            | Action::ScenePage(_)
            | Action::PreviewSound(_)
            | Action::StopPreviewSound
            | Action::Field(_)
            | Action::Assets
            | Action::Materials
            | Action::WallSideMaterials(_) => self.selection_ui_action(action),
            Action::Components(_) => {
                let _presets = self.game_mode_action(action)?;
                self.component_action(action)
            }
            Action::Place(_)
            | Action::ApplyPlacement
            | Action::CancelPlacement
            | Action::ChainWalls
            | Action::ThumbnailSize
            | Action::CheckSavedLevels
            | Action::BuildLevel(_)
            | Action::CancelLevelCheck
            | Action::New
            | Action::Open
            | Action::Save
            | Action::Capture
            | Action::Workspace
            | Action::Help
            | Action::OperationDetails
            | Action::OperationPage(_)
            | Action::OperationDismiss
            | Action::Undo
            | Action::Redo
            | Action::Add(_)
            | Action::OpenPhysicsProp
            | Action::PlacePhysicsProp
            | Action::TogglePhysicsPropLock
            | Action::TogglePhysicsPropPickup
            | Action::TogglePhysicsPropNpcOnly
            | Action::Delete
            | Action::Duplicate
            | Action::Focus
            | Action::Grid
            | Action::Mode
            | Action::Snap
            | Action::Step
            | Action::Nudge(_, _)
            | Action::DoorAssets
            | Action::MaterialTarget
            | Action::BrowserTheme
            | Action::ResetWallSideMaterial
            | Action::Page(_)
            | Action::ClosePopup
            | Action::ConfirmCancel
            | Action::ConfirmSave
            | Action::ConfirmDiscard => self.global_action(action),
            Action::DockTab(_)
            | Action::DockCatalog(_)
            | Action::CommandSearch
            | Action::CommandPage(_)
            | Action::BrowserSearch
            | Action::DockChoose(_)
            | Action::ChooseAsset(_)
            | Action::Asset(_) => self.dock_action(action),
            Action::BuildDetails | Action::CopyBuildError | Action::ExportBuildLog => {
                Ok(self.build_feedback_action(action, window))
            }
            Action::Stop => Err("Start Test Map before stopping it.".into()),
        }
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only dock presentation and its explicit selection command belong here."
    )]
    fn dock_action(&mut self, action: Action) -> Result<bool, String> {
        use ui::dock::{Catalog, Tab};
        match action {
            Action::DockTab(tab) => {
                let catalog = match tab {
                    Tab::Build => Catalog::Materials,
                    Tab::Assets => Catalog::Models,
                    Tab::Lighting => Catalog::Fixtures,
                };
                self.dock.show_catalog(tab, catalog);
                self.navigation.visible = false;
            }
            Action::DockCatalog(catalog) => {
                let tab = match catalog {
                    Catalog::Fixtures => Tab::Lighting,
                    Catalog::Models | Catalog::Doors | Catalog::Materials => Tab::Assets,
                };
                self.dock.show_catalog(tab, catalog);
            }
            Action::CommandSearch => self.focus_command_search(),
            Action::CommandPage(next) => self.command_page(next),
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
        self.remember_edit_context();
        self.invalidate_chrome();
        if self.runtime_active() || self.runtime_preparing() {
            if matches!(action, Action::Stop | Action::Cancel) {
                self.stop_runtime();
                return Ok(());
            }
            if !matches!(action, Action::Capture | Action::New | Action::Open) {
                return Err("Return to editing before changing the scene.".into());
            }
        }
        self.update_room_selection(action);
        self.end_unrelated_pick(action);
        if matches!(action, Action::Mode) {
            self.view_action(action);
            return Ok(());
        }
        if matches!(
            action,
            Action::Place(_)
                | Action::Add(_)
                | Action::Author(_)
                | Action::Escalator(_)
                | Action::Select(_)
                | Action::Delete
                | Action::Play
                | Action::Build
                | Action::New
                | Action::Open
        ) {
            self.cancel_elevator_tool();
        }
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
                | Action::EmitterClock
                | Action::EmitterReset
                | Action::GamePick(_)
                | Action::ToggleLightMount
                | Action::MountSurface
                | Action::MountApply
                | Action::MountTarget(_)
        ) && !matches!(action, Action::Components(page) if !page.section.requires_selection())
            && self.selected.is_some_and(|id| !self.editable(id))
        {
            return Err(
                "Selection is locked or hidden. Show and unlock it in Layers before editing."
                    .into(),
            );
        }
        self.end_unrelated_placement(action);
        if matches!(self.popup, Some(Popup::Workspace))
            && !matches!(
                action,
                Action::Workspace | Action::CommandSearch | Action::CommandPage(_)
            )
        {
            self.popup = None;
        }
        if !self.route_action(action, window)? {
            return Err("This command is unavailable in the current selection or panel.".into());
        }
        Ok(())
    }

    fn end_unrelated_placement(&mut self, action: Action) {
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
                    | Action::CommandSearch
                    | Action::CommandPage(_)
                    | Action::Help
                    | Action::OperationDetails
                    | Action::OperationPage(_)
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
            Action::CheckSavedLevels => self.check_saved_levels()?,
            Action::BuildLevel(index) => self.build_saved_level(index)?,
            Action::CancelLevelCheck => self.build_status.invalidate(),
            Action::New => {
                self.stop_runtime();
                if self.compile.is_some() {
                    return Err("Finish the build before creating a map.".into());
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
                self.browser.reset_picker();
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
        let model = self
            .chosen_prop()
            .ok_or("Choose a model in Assets before opening Physics Prop.")?;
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
        let position = self.supported_position(true)?;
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
            if let Some(model) = self.chosen_prop().map(str::to_owned) {
                return self.place_catalog_prop(&model);
            }
            let _opened = self.selection_ui_action(Action::Assets)?;
            self.status = "Choose a model, then Place to add it to the room.".into();
            return Ok(());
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
        if kind == ObjectKind::FloorRegion {
            let _opened = self.authoring_action(Action::Author(
                super::authoring::Command::Open(super::authoring::Tool::GlobalRegion),
            ))?;
            let _created = self.authoring_action(Action::Author(super::authoring::Command::New))?;
            return Ok(());
        }
        self.add_gameplay(kind)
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
            Action::PlayExport => self.play_export()?,
            Action::ExportFolder => self.reveal_export()?,
            Action::Build => {
                self.play_floor_pick = None;
                self.start_build()?;
            }
            Action::Play => {
                self.play_floor_pick = None;
                self.start_play(None)?;
            }
            Action::PlayOptions => {
                if self.compile.is_some() {
                    return Err("A build is already running".into());
                }
                self.play_floor_pick = None;
                self.popup = Some(Popup::PlayOptions);
            }
            Action::PlayerPick => {
                self.retire_construction();
                self.navigation.pick_goal = None;
                self.viewport.cancel_navigation();
                self.popup = None;
                self.ui_focus = None;
                self.play_floor_pick = Some(super::play_here::FloorTarget::Start);
                self.status = "Player Start  /  Click a visible, clear floor. Face the view direction. Esc cancels.".into();
            }
            Action::PlayerFace => self.aim_player_start()?,
            Action::PlayCamera => self.play_camera()?,
            Action::PlayFloor => {
                if self.compile.is_some() {
                    return Err("A build is already running".into());
                }
                self.popup = None;
                self.play_floor_pick = Some(super::play_here::FloorTarget::Test);
                self.navigation.pick_goal = None;
                self.viewport.cancel_navigation();
                self.status =
                    "Play here: click a visible floor. Esc cancels; saved spawn stays unchanged."
                        .into();
            }
            Action::Cancel => {
                self.play_floor_pick = None;
                if let Some(job) = &mut self.compile {
                    job.cancel();
                    self.status = "Cancelling safely...".into();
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
            Action::Snap => {
                self.view.snap = !self.view.snap;
                self.refresh_wall_cursor();
            }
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
        self.remember_edit_context();
        let reviewing = self.safety_report.is_some();
        if let Some(document) = &mut self.document {
            let changed = match document.restore_history(redo) {
                Ok(changed) => changed,
                Err(error) => {
                    self.report(Err(error));
                    return;
                }
            };
            self.status = if changed {
                self.selected = document.selection();
                self.changed();
                if redo {
                    "Redo applied."
                } else {
                    "Undo applied."
                }
            } else {
                "No history step available."
            }
            .into();
            if reviewing && changed {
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

    pub(super) fn place_catalog_prop(&mut self, id: &str) -> Result<(), String> {
        match id {
            crate::engine::electrical_panel::MODEL => return self.start_electrical_panel(),
            crate::engine::escalator::MODEL => return self.start_escalator(false),
            _ => {}
        }
        self.start_prop_placement(id)
    }

    pub(super) fn assign_wall_side_material(
        &mut self,
        material: Option<&str>,
    ) -> Result<(), String> {
        if self.placement.is_some() || self.escalator.is_some() || self.elevators.mode.is_some() {
            return Err("Finish or cancel placement".into());
        }
        let Some(Popup::Library {
            wall_side: Some((id, side)),
            materials: _,
            page: _,
        }) = self.popup
        else {
            return Err("Open a specific wall side first".into());
        };
        if self.selected != Some(id) || !self.editable(id) {
            return Err("The wall selection changed or is locked or hidden".into());
        }
        let document = self.document.as_mut().ok_or("Open a project first")?;
        if document.set_wall_side_material(id, side, material)? {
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
        if self.page_trim_finish(forward) || self.page_physical(forward) {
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
        if matches!(self.popup, Some(Popup::BuildStatus)) {
            self.build_status.page = if forward {
                self.build_status
                    .page
                    .saturating_add(1)
                    .min(self.build_status.rows.len().saturating_sub(1) / 4)
            } else {
                self.build_status.page.saturating_sub(1)
            };
            return;
        }
        if let Some(Popup::ScriptHandlers {
            target: _,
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
                                        | super::gameplay_actions::GameplayChoice::NewEntity
                                        | super::gameplay_actions::GameplayChoice::NewSpawn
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

    pub(super) fn start_build(&mut self) -> Result<(), String> {
        if self.compile.is_some() || self.runtime_active() || self.runtime_preparing() {
            return Err("Stop the current test or build before starting Build Map".into());
        }
        if self.package_session.is_some() {
            return self.update_package(None);
        }
        let kind = OperationKind::FinalBuild;
        self.save_for(kind)?;
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let job = CompileJob::start(doc.project(), doc.level_id());
        self.compile = Some(self.track_compiler_start(kind, job)?);

        self.status = "Compiling saved source...".into();

        Ok(())
    }

    pub(super) fn field_label(&self, field: usize) -> &'static str {
        if let Some(edge) = super::document::room_resize::Edge::from_field(field) {
            return edge.prompt();
        }
        if let Some((_, label, placement)) = opening_control(field) {
            let Ok(axis) = self.selected_wall().map(WallDef::axis) else {
                return label;
            };
            return match (placement, axis) {
                (DoorwayPlacement::Arched(OpeningShape::FloorArch), WallAxis::X) => {
                    "Floor arch at world X (m)"
                }
                (DoorwayPlacement::Arched(OpeningShape::FloorArch), WallAxis::Z) => {
                    "Floor arch at world Z (m)"
                }
                (DoorwayPlacement::Arched(_), WallAxis::X) => "Arch at world X (m)",
                (DoorwayPlacement::Arched(_), WallAxis::Z) => "Arch at world Z (m)",
                (DoorwayPlacement::Rectangular, WallAxis::X) => "Doorway at world X (m)",
                (DoorwayPlacement::Rectangular, WallAxis::Z) => "Doorway at world Z (m)",
                (DoorwayPlacement::WithLeaf | DoorwayPlacement::StyledLeaf(_), WallAxis::X) => {
                    "Door at world X (m)"
                }
                (DoorwayPlacement::WithLeaf | DoorwayPlacement::StyledLeaf(_), WallAxis::Z) => {
                    "Door at world Z (m)"
                }
            };
        }
        match field {
            super::escalators::LENGTH_FIELD => "Escalator length including plates (m)",
            super::document::wall_edit::SPLIT_FIELD => "Wall split world coordinate (m)",
            CHIMNEY_HEIGHT_FIELD => "Chimney top above hood underside (local m)",
            11 => "Pitch (degrees)",
            12 => "Roll (degrees)",
            100.. => super::gameplay_actions::number_setting(field)
                .map_or("Gameplay property", |(_, name)| name),
            7 => "Opening X (m)",
            8 => "Opening Z (m)",
            9 => "Opening width (m)",
            10 => "Opening depth (m)",
            0 if matches!(self.selected, Some(ObjectId::Room(_))) => "West X (m)",
            0 => "X (m)",
            1 if matches!(self.selected, Some(ObjectId::Room(_))) => "Floor elevation (m)",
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
            2 if matches!(self.selected, Some(ObjectId::Room(_))) => "North Z (m)",
            2 => "Z (m)",
            3 if matches!(self.selected, Some(ObjectId::Room(_))) => "Width from west edge (m)",
            3 if matches!(self.selected, Some(ObjectId::Prop(_))) => "Uniform scale",
            3 if matches!(self.selected, Some(ObjectId::Pillar(_))) => "Diameter (m)",
            3 if matches!(self.selected, Some(ObjectId::WallSegment(_))) => "Length (m)",
            3 => "Width (m)",
            4 if matches!(self.selected, Some(super::document::ObjectId::Ramp(_))) => {
                "Signed ramp rise (m)"
            }
            4 if matches!(self.selected, Some(ObjectId::Room(_))) => "Room height to eaves (m)",
            4 => "Height (m)",
            5 if matches!(self.selected, Some(ObjectId::Room(_))) => "Depth from north edge (m)",
            5 if matches!(self.selected, Some(ObjectId::Door(_))) => "Door thickness (m)",
            5 if matches!(self.selected, Some(ObjectId::WallSegment(_))) => "Wall thickness (m)",
            5 => "Depth (m)",
            6 if matches!(self.selected, Some(ObjectId::Decal(_))) => "In-plane spin (degrees)",
            6 if matches!(self.selected, Some(ObjectId::Ramp(_))) => "Turn (degrees)",
            6 if matches!(self.selected, Some(ObjectId::WallSegment(_))) => "Heading (degrees)",
            6 => "Yaw (degrees)",
            _ => "Transform value",
        }
    }

    pub(super) fn field(&self, field: usize) -> Result<f32, String> {
        if field == CHIMNEY_HEIGHT_FIELD {
            let (_, duct) = self.selected_hood()?;
            return Ok(duct.height());
        }
        if field == super::document::wall_edit::SPLIT_FIELD || opening_control(field).is_some() {
            let wall = self.selected_wall()?;
            return Ok(wall.length().mul_add(0.5, wall_origin(wall)));
        }
        if super::document::room_resize::Edge::from_field(field).is_some() {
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
        let mut candidate = doc.raw().clone();
        let object = super::document::objects::object_mut(&mut candidate, id)?;
        drop(object.insert("chimney_height".into(), serde_json::Value::from(value)));
        self.check_focused_edit(&candidate)?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .accept_edit(candidate)?;
        self.changed();
        self.status = "Chimney height updated. Cmd/Ctrl Z to undo.".into();
        Ok(())
    }

    fn selected_wall(&self) -> Result<&WallDef, String> {
        let Some(super::document::ObjectId::Wall(index)) = self.selected else {
            return Err("Select a wall first".into());
        };
        self.document
            .as_ref()
            .and_then(|doc| doc.level().walls.get(index))
            .ok_or_else(|| "Select a wall first".into())
    }

    fn edit_wall_at(
        &mut self,
        coordinate: f32,
        opening: Option<DoorwayPlacement>,
    ) -> Result<(), String> {
        let Some(id @ super::document::ObjectId::Wall(index)) = self.selected else {
            return Err("Select a wall first".into());
        };
        if !self.editable(id) {
            return Err("Unlock and show the wall first".into());
        }
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let (candidate, selection) = if let Some(placement) = opening {
            let wall = self.selected_wall()?;
            let offset = coordinate - wall_origin(wall);
            if !(0.0..=wall.length()).contains(&offset) {
                return Err("Choose a coordinate on the selected wall.".into());
            }
            doc.doorway_candidate(index, DoorwayTarget::WallFace(offset), placement)?
        } else {
            doc.wall_split_candidate(index, coordinate)?
        };
        self.check_focused_edit(&candidate)?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .accept_edit(candidate)?;
        self.selected = Some(selection);
        self.changed();
        self.status = if opening.is_some() {
            "Opening placed. Cmd/Ctrl Z undoes the entire edit."
        } else {
            "Wall split in one undo step; the higher-coordinate piece is selected."
        }
        .into();
        Ok(())
    }

    fn apply_room_edge(
        &mut self,
        edge: super::document::room_resize::Edge,
        value: f32,
    ) -> Result<(), String> {
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let candidate = doc.prepare_candidate(doc.room_edge_raw(
            self.selected.ok_or("Select a room")?,
            edge,
            value,
        )?)?;
        self.check_focused_edit(candidate.raw())?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .commit_candidate(candidate)?;
        self.changed();
        self.status = "Room edge applied as one undo step.".into();
        Ok(())
    }

    pub(super) fn apply_field(&mut self, field: usize, value: f32) -> Result<(), String> {
        if !value.is_finite() {
            return Err("Enter a finite number".into());
        }
        if field == super::document::wall_edit::SPLIT_FIELD {
            return self.edit_wall_at(value, None);
        }
        if let Some((_, _, placement)) = opening_control(field) {
            return self.edit_wall_at(value, Some(placement));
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
        if let Some(edge) = super::document::room_resize::Edge::from_field(field) {
            return self.apply_room_edge(edge, value);
        }
        // An exact coordinate is authoritative. Nudges already add the active
        // step, preserving any intentional offset from the world grid.
        if (7..=10).contains(&field) {
            if field >= 9 && value <= 0.0 {
                return Err("Opening width and depth must be positive".into());
            }
            *self
                .opening_rect
                .as_mut()
                .and_then(|rect| rect.get_mut(field.saturating_sub(7)))
                .ok_or("Open room shape tools first")? = value;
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
        let candidate = doc.prepare_placement(id, transform, Some(&self.catalog))?;
        self.check_focused_edit(candidate.raw())?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .commit_candidate(candidate)?;
        self.changed();
        self.status = "Transform updated. Cmd/Ctrl Z to undo.".into();
        Ok(())
    }

    pub(super) fn poll_jobs(&mut self) {
        if let Some(result) = self.player.as_mut().and_then(super::process::PlayJob::poll) {
            self.player = None;
            self.invalidate_chrome();
            match result {
                PlayOutcome::Returned => self.status = "Returned from the exported game.".into(),
                PlayOutcome::Stopped => self.status = "Player stopped.".into(),
                PlayOutcome::Failed(message) => self.report(Err(message)),
            }
        }
        if let Some(job) = &mut self.compile {
            if job.cancelling() {
                self.status = "Cancelling at a safe compiler boundary...".into();
            } else if let Some(progress) = job.progress() {
                self.status = format!(
                    "{} / {}{}",
                    progress.source,
                    progress.stage,
                    progress.work.as_ref().map_or_else(
                        || " ...".into(),
                        |work| format!(" {}/{} {}", work.completed, work.total, work.unit)
                    )
                );
            }
            if let Some(outcome) = job.poll()
                && let Some(finished) = self.compile.take()
            {
                self.finish_build(outcome, &finished);
                if std::mem::take(&mut self.close_after_job) && !self.closing {
                    self.request(Pending::Close);
                }
            }
        }
    }

    fn finish_build(&mut self, outcome: BuildOutcome, job: &CompileJob) {
        let output = job.output();
        let project_operation = self.project_operation.take();
        let kind = project_operation.as_ref().map_or(
            OperationKind::FinalBuild,
            super::projects::Operation::feedback_kind,
        );
        match outcome {
            BuildOutcome::Succeeded(report) => {
                self.clear_operation_failure(kind);
                if kind.publishes_package() && self.document.is_some() {
                    if job.member().is_none() {
                        self.complete_export = Some(output.to_owned());
                    }
                    self.last_package = Some(super::package_session::Published {
                        publication: job.publication.clone(),
                        path: output.to_owned(),
                        member: job.member().map(str::to_owned),
                        revision: job.revision(),
                    });
                    self.build_status.invalidate();
                }
                if let Some(operation) = project_operation {
                    let result = self.finish_project_operation(operation, output, &report, job);
                    if let Err(error) = &result {
                        self.retain_operation_failure(
                            kind,
                            format!("The compiler reported success. The editor could not finish the operation.\n{error}"),
                        );
                    }
                    self.report(result);
                } else {
                    let result = if report.rebuilt { "Built" } else { "Reused" };
                    self.status = format!(
                        "{result} {} ({} bytes). Project > Play export or Show folder.",
                        output.display(),
                        report.bytes
                    );
                }
                if kind.publishes_package() {
                    if self
                        .document
                        .as_ref()
                        .is_some_and(|doc| doc.is_dirty() || Some(doc.revision()) != job.revision())
                    {
                        self.status
                            .insert_str(0, "This output is from an earlier revision. ");
                    }
                    for warning in &report.warnings {
                        self.status.push(' ');
                        self.status.push_str(warning);
                    }
                }
            }
            BuildOutcome::Failed(error) => {
                if matches!(project_operation, Some(super::projects::Operation::Export)) {
                    self.remember_export_failure(output, &error);
                }
                self.finish_build_issue(kind, Issue::Failed, job, error);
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
                self.finish_build_issue(kind, issue, job, message);
            }
            BuildOutcome::Cancelled { retained: true } => {
                self.finish_build_issue(
                    kind,
                    Issue::CleanupIncomplete,
                    job,
                    job.diagnostics().into(),
                );
            }
            BuildOutcome::Cancelled { retained: false } => {
                let saved = if self.package_session.is_some() && self.has_unsaved_changes() {
                    " Edits are still in the open copy. Use Update to publish them."
                } else if kind.saves_before_compile() {
                    " Saved edits are kept."
                } else {
                    ""
                };
                self.status = format!("{} cancelled.{saved}", kind.label());
            }
        }
    }

    fn finish_build_issue(
        &mut self,
        kind: OperationKind,
        issue: Issue,
        job: &CompileJob,
        error: String,
    ) {
        crate::engine::logging::warn(&error);
        self.status = format!("{} {}.", kind.label(), issue.label());
        self.retain_operation_issue(kind, issue, error, Some(job));
    }
}

pub(super) const CHIMNEY_HEIGHT_FIELD: usize = 26;

// Use the ordinary numeric argument sheet and the same checked placement
// operations as a wall-face click. The two arch profiles never fit a leaf.
pub(super) const OPENING_CONTROLS: [(usize, &str, DoorwayPlacement); 4] = [
    (27, "Arch", DoorwayPlacement::Arched(OpeningShape::Arch)),
    (
        28,
        "Floor arch",
        DoorwayPlacement::Arched(OpeningShape::FloorArch),
    ),
    (29, "Doorway", DoorwayPlacement::Rectangular),
    (30, "Door", DoorwayPlacement::WithLeaf),
];

fn opening_control(field: usize) -> Option<(usize, &'static str, DoorwayPlacement)> {
    OPENING_CONTROLS
        .into_iter()
        .find(|(index, _, _)| *index == field)
}

fn wall_origin(wall: &WallDef) -> f32 {
    let (x, z) = wall.length_origin();
    match wall.axis() {
        WallAxis::X => x,
        WallAxis::Z => z,
    }
}

fn draw_numeric_hint(v: &mut Paint<'_>) {
    ui::text(
        v,
        "Exact values keep their offset from the grid.",
        140.0,
        130.0,
        ui::INK,
        65,
    );
}
