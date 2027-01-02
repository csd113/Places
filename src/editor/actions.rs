//! Route editor commands to the owning tools and document operations.

pub(super) mod assets;
pub(super) mod components;
mod fields;
pub(super) mod gameplay;
mod geometry;
mod modal;
mod safety;

pub(super) use fields::{CHIMNEY_HEIGHT_FIELD, OPENING_CONTROLS};
pub(super) use modal::{Pending, Popup};

use super::{
    App,
    document::{ObjectId, ObjectKind},
    ui::{self, Action},
};
use sdl3::video::Window;

impl App {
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
                    | Action::GamePick(super::actions::gameplay::GameplayChoice::Fixture)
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
            ObjectKind::Wall => {
                return self.start_placement(super::tools::construction::Tool::Wall);
            }
            ObjectKind::Door => {
                return self.start_placement(super::tools::construction::Tool::Door);
            }
            ObjectKind::Light => {
                return self.start_placement(super::tools::construction::Tool::Light);
            }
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
                                    super::actions::gameplay::GameplayChoice::Fixture
                                        | super::actions::gameplay::GameplayChoice::EntityModel
                                        | super::actions::gameplay::GameplayChoice::NewEntity
                                        | super::actions::gameplay::GameplayChoice::NewSpawn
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
}
