//! Modal panels, pending project changes and input capture.

use super::fields::opening_control;
use crate::editor::{
    App, authoring,
    build::feedback,
    document,
    document::ObjectId,
    input::pointer_on_control,
    projects, tools,
    ui::{self, Action, Hit, Paint},
};
use document::wall_edit::WallSide;
use sdl3::{event::Event, video::Window};
use std::path::PathBuf;

#[derive(Clone)]
pub(in crate::editor) enum Pending {
    New(PathBuf, document::NewLevel),
    Open,
    Close,
}

pub(in crate::editor) enum Popup {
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
    Stairs(Box<tools::stairs::Wizard>),
    DoorAssets,
    BuildStatus,
    Elevators,
    Authoring(authoring::Section),
    Logic(Box<tools::logic::Draft>),
    PropHunt(Box<tools::prop_hunt::Panel>),
    Spawns(Box<tools::spawns::Draft>),
    ScriptScope(Box<tools::scripting::Scope>),
    Physical(Box<tools::physical::Draft>),
    AuthoringForm(Box<authoring::Draft>),
    TrimFinish {
        draft: Box<authoring::Draft>,
        page: usize,
    },
    SceneSearch(String),
    Transform(Box<tools::transform::Draft>),
    Mount(Box<tools::mounting::Draft>),
    Duct(Box<tools::ducts::Draft>),
    Reuse(Box<tools::reuse::Draft>),
    Project,
    ProjectMembers(projects::Picker),
    Thumbnail,
    ProjectText {
        field: projects::Field,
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
        target: tools::scripting::BindingTarget,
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
        options: document::physics_placement::Options,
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
        field: document::components::Field,
        value: String,
        page: ui::components::Page,
        error: Option<String>,
    },
    GameplayChoices {
        choice: crate::editor::actions::gameplay::GameplayChoice,
        page: usize,
    },
    Shape,
    Safety {
        index: usize,
        preview: bool,
    },
}

impl Popup {
    pub(in crate::editor) const fn number(field: usize, value: String) -> Self {
        Self::Number {
            field,
            value,
            touched: false,
            error: None,
        }
    }

    pub(in crate::editor) const fn is_number(&self) -> bool {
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
            crate::editor::playtest::play_here::PANEL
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
            Self::Lighting => tools::lighting::draw(app, v, hits),
            Self::Flicker => tools::flicker::draw(app, v, hits),
            Self::Template => tools::templates::draw(app, v, hits),
            Self::Cinematics => tools::cinematics::draw(app, v, hits),
            Self::Behavior => tools::behavior::draw(app, v, hits),
            Self::BuildStatus => crate::editor::build::status::draw(app, v, hits),
            Self::Elevators => tools::elevators::draw(app, v, hits),
            Self::Authoring(_) | Self::AuthoringForm(_) => authoring::draw(app, v, hits),
            Self::Stairs(wizard) => tools::stairs::draw(app, v, hits, wizard),
            Self::TrimFinish { draft, page } => {
                authoring::draw_trim_finish(app, draft, *page, v, hits);
            }
            Self::Reuse(draft) => tools::reuse::draw(app, draft, v, hits),
            Self::Duct(draft) => tools::ducts::draw(draft, v, hits),
            Self::Spawns(draft) => tools::spawns::draw(app, draft, v, hits),
            Self::ScriptScope(scope) => tools::scripting::draw(scope, v, hits),
            Self::PropHunt(panel) => ui::prop_hunt::draw(app, panel, v, hits),
            Self::Logic(draft) => tools::logic::draw(app, draft, v, hits),
            Self::Physical(draft) => tools::physical::draw(app, draft, v, hits),
            Self::Mount(draft) => tools::mounting::draw(draft, v, hits),
            Self::Transform(draft) => ui::transform_popup(app, draft, v, hits),
            Self::Project
            | Self::ProjectMembers(_)
            | Self::Thumbnail
            | Self::ProjectText {
                field: _,
                value: _,
                error: _,
            } => projects::draw(app, v, hits),
            Self::OperationDetails => feedback::draw_details(app, v, hits),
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
            Self::Open => projects::draw_open(v, hits),
            Self::PlayOptions => crate::editor::playtest::play_here::draw(v, hits),
            Self::WallSigns => tools::signs::draw(app, v, hits),
            Self::Layers => crate::editor::focus::draw(app, v, hits),
            Self::SceneSearch(value) => crate::editor::selection::draw_search(app, v, hits, value),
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
        feedback::draw_field_error(vertices, message, [140.0, 120.0], 57, 7);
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

impl App {
    pub(in crate::editor) fn request(&mut self, pending: Pending) {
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

    pub(super) fn confirm_action(&mut self, action: Action) -> Result<(), String> {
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

    pub(in crate::editor) fn modal_event(
        &mut self,
        event: &Event,
        window: &Window,
        hits: &[Hit],
    ) -> bool {
        // Finish captured manipulation before the dock can consume Tab, Enter
        // or a wheel event and transfer focus to a different command.
        if self.translation.is_some() {
            return self.drag_event(event, window);
        }
        if self.wall_drag.is_some() {
            return self.construction_event(event, window);
        }
        if self.viewport.drag_camera(event) {
            return true;
        }
        if self.command_search_event(event, window, hits) {
            return true;
        }
        if self.popup.is_none()
            && !(self.escalator.is_some()
                && matches!(
                    event,
                    Event::MouseMotion {
                        timestamp: _,
                        window_id: _,
                        which: _,
                        mousestate: _,
                        x: _,
                        y: _,
                        xrel: _,
                        yrel: _,
                    }
                ))
            && pointer_on_control(event, window, hits)
        {
            return false;
        }
        self.browser_event(event, window)
            || (self.popup.is_none() && self.focus_event(event, window, hits))
            || self.elevator_event(event, window)
            || (self.popup.is_none() && self.escalator_event(event, window))
            || self.reuse_event(event)
            || (self.popup.is_none() && self.construction_event(event, window))
            || self.prop_hunt_event(event, window)
            || self.flicker_event(event)
            || self.template_event(event)
            || self.behavior_event(event, window, hits)
            || self.cinematic_event(event, window, hits)
            || self.stair_event(event)
            || self.drag_event(event, window)
            || self.frosting_event(event, window, hits)
            || self.authoring_event(event)
            || self.project_picker_event(event)
            || self.project_text_event(event, window)
            || self.script_event(event, window)
            || self.component_text_event(event)
            || self.physical_event(event)
            || self.logic_event(event)
            || self.spawn_event(event)
            || self.transform_event(event)
            || self.search_event(event)
            || self.numeric_event(event)
            || self.focus_event(event, window, hits)
    }
}
