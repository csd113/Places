//! Project controls grouped away from the scene and transform workspace.
mod members;
pub(super) use members::Picker;

use super::Document;
use crate::engine::paths;
use sdl3::video::Window;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sdl3::event::Event;
use sdl3::keyboard::Keycode;

use super::{
    App,
    actions::Popup,
    build::feedback::{self, Kind as OperationKind},
    process::CompileJob,
    ui::{self, Action, Hit, Paint},
};

use super::build::package_session::PackageSession;
use crate::map_compiler::job;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    LevelTitle,
    LevelDescription,
    Name,
    Author,
    Version,
    Description,
    Thumbnail,
    NewMap,
    AddLevel,
    Export,
    Import,
    ImportJson,
    OpenFilePath,
    JsonDestination,
    Destination,
    Transitions,
}
pub(super) enum Operation {
    Export,
    Import,
    Check,
    OpenPackage(PackageSession),
    UpdatePackage(Option<super::actions::Pending>),
}

pub(super) struct ExportRetry {
    pub path: PathBuf,
    pub error: Option<String>,
}

impl Operation {
    pub(super) const fn feedback_kind(&self) -> OperationKind {
        match self {
            Self::Export => OperationKind::Export,
            Self::Import => OperationKind::Recover,
            Self::Check => OperationKind::Check,
            Self::OpenPackage(_) => OperationKind::OpenPackage,
            Self::UpdatePackage(_) => OperationKind::UpdatePackage,
        }
    }
}

impl Field {
    const fn creating(self) -> bool {
        matches!(self, Self::NewMap | Self::AddLevel)
    }

    fn metadata_key(self) -> Result<&'static str, String> {
        match self {
            Self::Name => Ok("name"),
            Self::LevelTitle => Ok("display_name"),
            Self::LevelDescription => Ok("member_description"),
            Self::Author => Ok("author"),
            Self::Version => Ok("package_version"),
            Self::Description => Ok("description"),
            Self::Thumbnail
            | Self::NewMap
            | Self::AddLevel
            | Self::Export
            | Self::Import
            | Self::ImportJson
            | Self::OpenFilePath
            | Self::JsonDestination
            | Self::Destination
            | Self::Transitions => Err("This project operation is not a metadata field".into()),
        }
    }

    fn value(self, doc: &super::document::Document) -> String {
        match self {
            Self::Name => doc.manifest().name.clone(),
            Self::LevelTitle => doc
                .manifest()
                .level(Some(doc.level_id()))
                .map_or_default(|record| record.display_name.clone()),
            Self::LevelDescription => doc
                .manifest()
                .level(Some(doc.level_id()))
                .map_or_default(|record| record.description.clone()),
            Self::Author => doc.manifest().author.clone(),
            Self::Version => doc.manifest().package_version.to_string(),
            Self::Description => doc.manifest().description.clone(),
            Self::Export => doc
                .root()
                .join(format!("{}.placesmap", doc.manifest().id))
                .display()
                .to_string(),
            Self::Transitions => doc.level().transitions.join(", "),
            Self::Thumbnail
            | Self::NewMap
            | Self::AddLevel
            | Self::Import
            | Self::ImportJson
            | Self::OpenFilePath
            | Self::JsonDestination
            | Self::Destination => String::new(),
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Name => "Project name",
            Self::LevelTitle => "Selected map menu title (blank uses stable ID)",
            Self::LevelDescription => "Selected level description",
            Self::Author => "Author",
            Self::Version => "Package release version (major.minor.patch)",
            Self::Description => "Description",
            Self::Thumbnail => "Selected level thumbnail: existing PNG file path",
            Self::NewMap => "New map name",
            Self::AddLevel => "New level name",
            Self::Export => "Export complete project to .placesmap",
            Self::Import => "Recover editable sources from project .placesmap",
            Self::ImportJson => "Import standalone JSON into this project (keeps its stable ID)",
            Self::OpenFilePath => "Standalone .json or source-bearing .placesmap file path",
            Self::JsonDestination => {
                "Create a NEW project folder for this map (original untouched)"
            }
            Self::Transitions => "Allowed destinations for this level (comma-separated stable IDs)",
            Self::Destination => "Recover into NEW folder (existing folders are refused)",
        }
    }
}

pub(super) fn draw_open(v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::text(v, "OPEN EXISTING CONTENT", 140.0, 80.0, ui::INK, 60);
    for (y, label, action) in [
        (98.0, "Project folder", Action::OpenProjectFolder),
        (118.0, "JSON map or .placesmap", Action::OpenMapFile),
        (
            138.0,
            "Paste map file path",
            Action::ProjectField(Field::OpenFilePath),
        ),
        (181.0, "Cancel", Action::ClosePopup),
    ] {
        ui::popup_button(v, hits, [140.0, y, 240.0, 15.0], label, action);
    }
}

pub(super) fn draw(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::dim_window(app, v, 0.7);
    ui::rect(v, [20.0, 26.0, 440.0, 210.0], [0.075, 0.11, 0.14, 1.0]);
    if let Some(Popup::ProjectMembers(picker)) = &app.popup {
        picker.draw(app, v, hits);
        return;
    }
    if matches!(app.popup, Some(Popup::Thumbnail)) {
        draw_thumbnail(app, v, hits);
        return;
    }
    ui::text(
        v,
        match &app.popup {
            Some(Popup::ProjectText {
                field: Field::NewMap,
                value: _,
                error: _,
            }) => "NEW MAP",
            Some(Popup::ProjectText {
                field: Field::AddLevel,
                value: _,
                error: _,
            }) => "ADD LEVEL",
            _ => "PROJECT / SOURCES AND DISTRIBUTION",
        },
        30.0,
        36.0,
        ui::INK,
        100,
    );
    if let Some(Popup::ProjectText {
        field,
        value,
        error,
    }) = &app.popup
    {
        draw_text(
            v,
            hits,
            *field,
            value,
            error.as_deref(),
            app.focused_action() == Some(Action::ProjectInput),
        );
        if field.creating() {
            return;
        }
    } else {
        draw_project(app, v, hits);
        if let Some(package) = &app.last_package {
            ui::popup_button(
                v,
                hits,
                [30.0, 219.0, 104.0, 12.0],
                if app.player.is_some() {
                    "Stop player"
                } else {
                    "Play export"
                },
                Action::PlayExport,
            );
            ui::popup_button(
                v,
                hits,
                [139.0, 219.0, 87.0, 12.0],
                "Show folder",
                Action::ExportFolder,
            );
            let label = if app
                .document
                .as_ref()
                .is_some_and(|doc| doc.is_dirty() || package.revision != Some(doc.revision()))
            {
                format!("Earlier export · {}", package.file_label())
            } else {
                package.file_label().into_owned()
            };
            ui::text_px(v, &label, 231.0, 222.0, ui::MUTED, 150.0);
        }
    }
    ui::popup_button(
        v,
        hits,
        [388.0, 219.0, 60.0, 12.0],
        "Close",
        Action::ClosePopup,
    );
}

fn draw_thumbnail(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::text(
        vertices,
        "SELECTED LEVEL / MENU IMAGE",
        30.0,
        36.0,
        ui::INK,
        100,
    );
    for (left, width, label, action) in [
        (30.0, 100.0, "Choose PNG", Action::ThumbnailChoose),
        (
            136.0,
            100.0,
            "Paste path",
            Action::ProjectField(Field::Thumbnail),
        ),
        (242.0, 100.0, "Remove", Action::ThumbnailRemove),
        (348.0, 100.0, "Back", Action::Project),
    ] {
        let enabled = action != Action::ThumbnailRemove
            || app
                .document
                .as_ref()
                .and_then(super::Document::selected_thumbnail)
                .is_some();
        ui::button(
            vertices,
            hits,
            [left, 52.0, width, 14.0],
            label,
            action,
            enabled,
        );
    }
    ui::text(
        vertices,
        "16:9 PNG, up to 1280x720 / embedded on export",
        30.0,
        73.0,
        ui::INK,
        116,
    );
    ui::rect(
        vertices,
        [112.0, 86.0, 256.0, 144.0],
        [0.04, 0.065, 0.08, 1.0],
    );
    if app.thumbnail_image.is_none() {
        ui::text(
            vertices,
            "No valid image / menu fallback",
            132.0,
            148.0,
            ui::INK,
            60,
        );
    }
}

fn draw_text(
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    field: Field,
    value: &str,
    error: Option<&str>,
    focused: bool,
) {
    ui::text(v, field.label(), 30.0, 60.0, ui::INK, 116);
    ui::popup_button(v, hits, [30.0, 76.0, 420.0, 40.0], "", Action::ProjectInput);
    let input = format!("{value}{}", if focused { "|" } else { "" });
    for (row, line) in input
        .chars()
        .collect::<Vec<_>>()
        .chunks(101)
        .rev()
        .take(5)
        .rev()
        .enumerate()
    {
        ui::text(
            v,
            &line.iter().collect::<String>(),
            34.0,
            f32::from(u16::try_from(row).unwrap_or(0)).mul_add(7.0, 80.0),
            ui::INK,
            116,
        );
    }
    if let Some(message) = error {
        feedback::draw_field_error(v, message, [30.0, 122.0], 96, 5);
    } else if field.creating() {
        let preview = super::document::NewLevel::parse(value);
        let message = match preview {
            Ok(level) => format!("ID: {}", level.id),
            Err(_) if value.is_empty() => {
                "Use up to 96 printable ASCII characters, including a letter or number.".into()
            }
            Err(problem) => problem,
        };
        ui::text(v, &message, 30.0, 124.0, ui::INK, 104);
        ui::text(
            v,
            if field == Field::NewMap {
                "Enter chooses a parent folder. The new folder uses the ID. Esc cancels."
            } else {
                "Enter saves current edits and adds the level. Esc cancels."
            },
            30.0,
            137.0,
            ui::MUTED,
            104,
        );
    } else {
        ui::text(
            v,
            "Type or paste. Cmd/Ctrl A clears. Esc returns.",
            30.0,
            124.0,
            ui::INK,
            116,
        );
        ui::text(
            v,
            if field == Field::Export {
                "Saves edits, then builds every level into one package with editable sources."
            } else if field == Field::Version {
                "Enter three numbers separated by dots, for example 1.0.0."
            } else {
                "Metadata operations save current edits first. Built-in runtime assets only."
            },
            30.0,
            137.0,
            ui::MUTED,
            116,
        );
    }
    ui::popup_button(
        v,
        hits,
        [30.0, 169.0, 100.0, 14.0],
        if field == Field::NewMap {
            "Choose parent folder"
        } else if field == Field::AddLevel {
            "Add level"
        } else if field == Field::Export {
            "Export"
        } else {
            "Apply"
        },
        Action::ProjectApply,
    );
    ui::popup_button(
        v,
        hits,
        [140.0, 169.0, 100.0, 14.0],
        if field.creating() { "Cancel" } else { "Back" },
        if field == Field::NewMap {
            Action::ClosePopup
        } else {
            Action::Project
        },
    );
}
fn draw_project(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    if let Some(doc) = &app.document {
        ui::text(
            v,
            &format!(
                "{} v{} | {} level(s) | entry: {}",
                doc.manifest().id,
                doc.manifest().package_version,
                doc.manifest().levels.len(),
                doc.manifest().entry_level
            ),
            30.0,
            49.0,
            ui::INK,
            104,
        );
        ui::text(
            v,
            &format!("ID: {}", doc.level_id()),
            30.0,
            58.0,
            ui::MUTED,
            104,
        );
        for (row, (label, field)) in [
            ("Name", Field::Name),
            ("Author", Field::Author),
            ("Description", Field::Description),
            ("Level menu image >", Field::Thumbnail),
            ("Add level", Field::AddLevel),
            ("Selected map title", Field::LevelTitle),
            ("Selected map description", Field::LevelDescription),
            ("Package version", Field::Version),
        ]
        .into_iter()
        .enumerate()
        {
            ui::popup_button(
                v,
                hits,
                [
                    30.0,
                    f32::from(u16::try_from(row).unwrap_or(0)).mul_add(11.5, 66.0),
                    190.0,
                    10.0,
                ],
                label,
                if field == Field::Thumbnail {
                    Action::Thumbnail
                } else {
                    Action::ProjectField(field)
                },
            );
        }
        draw_level(doc, app.package_session.is_some(), v, hits);
    } else {
        ui::popup_button(
            v,
            hits,
            [238.0, 67.0, 210.0, 14.0],
            "Recover editable project",
            Action::ProjectField(Field::Import),
        );
    }
    ui::text(
        v,
        if app.document.is_some() && app.package_session.is_none() {
            "Complete export includes all playable levels and their editable sources."
        } else if app.package_session.is_some() {
            "Temporary project. Save or Update replaces the opened package with all levels and sources."
        } else {
            "Source recovery preserves authored bytes."
        },
        30.0,
        211.0,
        ui::INK,
        116,
    );
}

const fn project_export_control(opened_package: bool) -> (&'static str, Action) {
    if opened_package {
        ("Update opened package", Action::Build)
    } else {
        (
            "Export complete project",
            Action::ProjectField(Field::Export),
        )
    }
}

fn draw_level(
    doc: &super::document::Document,
    opened_package: bool,
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
) {
    draw_level_settings(v, hits);
    ui::popup_button(
        v,
        hits,
        [30.0, 159.0, 143.0, 13.0],
        &format!("Levels >  {}", doc.level_title()),
        Action::ProjectMembers,
    );
    ui::button(
        v,
        hits,
        [176.0, 159.0, 44.0, 13.0],
        "Next",
        Action::ProjectSelect(
            doc.level_ids()
                .position(|id| id == doc.level_id())
                .unwrap_or(0)
                .saturating_add(1)
                .checked_rem(doc.manifest().levels.len().max(1))
                .unwrap_or(0),
        ),
        doc.manifest().levels.len() > 1,
    );
    ui::popup_button(
        v,
        hits,
        [30.0, 177.0, 190.0, 13.0],
        "Use selected as entry",
        Action::ProjectEntry,
    );
    ui::popup_button(
        v,
        hits,
        [238.0, 177.0, 102.0, 13.0],
        if doc.level().crosshair {
            "Map crosshair: On"
        } else {
            "Map crosshair: Off"
        },
        Action::MapCrosshair,
    );
    ui::popup_button(
        v,
        hits,
        [346.0, 177.0, 102.0, 13.0],
        if doc.level().saving {
            "Gameplay saves: On"
        } else {
            "Gameplay saves: Off"
        },
        Action::MapSaving,
    );
    let (export_label, export_action) = project_export_control(opened_package);
    for (row, (label, action)) in [
        (export_label, export_action),
        (
            "Recover editable project",
            Action::ProjectField(Field::Import),
        ),
        ("Check project", Action::ProjectCheck),
        ("Check saved levels", Action::CheckSavedLevels),
        ("Import JSON map", Action::ProjectField(Field::ImportJson)),
    ]
    .into_iter()
    .enumerate()
    {
        ui::popup_button(
            v,
            hits,
            [
                238.0,
                f32::from(u16::try_from(row).unwrap_or(0)).mul_add(18.0, 67.0),
                210.0,
                14.0,
            ],
            label,
            action,
        );
    }
    ui::popup_button(
        v,
        hits,
        [238.0, 159.0, 210.0, 13.0],
        "Allowed transitions >",
        Action::ProjectField(Field::Transitions),
    );
    ui::popup_button(
        v,
        hits,
        [238.0, 195.0, 210.0, 13.0],
        if doc.manifest().menu_entry_only {
            "Explore menu: Entry only"
        } else {
            "Explore menu: All maps"
        },
        Action::ProjectMenuEntryOnly,
    );
}

fn draw_level_settings(v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    use ui::components::Section;
    for (x, label, page) in [
        (30.0, "Map settings >", Section::Map.first()),
        (126.0, "Game Modes >", Section::Modes.first()),
    ] {
        ui::popup_button(
            v,
            hits,
            [x, 195.0, 94.0, 13.0],
            label,
            Action::Components(page),
        );
    }
}

impl App {
    pub(super) fn remember_export_failure(&mut self, output: &Path, error: &str) {
        self.export_retry = Some(ExportRetry {
            path: output.to_path_buf(),
            error: Some(error.into()),
        });
    }

    fn open_selected_map_folder(&mut self) -> Result<(), String> {
        let (folder, kind) = if let Some(package) = &self.package_session {
            let origin = package.origin().to_path_buf();
            if !origin.is_file() {
                return Err(format!(
                    "The opened package is missing or was moved: {}",
                    origin.display()
                ));
            }
            let folder = origin
                .parent()
                .ok_or_else(|| format!("Package has no parent folder: {}", origin.display()))?
                .to_path_buf();
            (folder, "package")
        } else {
            let source = self
                .document
                .as_ref()
                .ok_or("Select a saved map before opening its folder")?
                .selected_source_path()
                .map_err(|error| {
                    format!(
                        "Cannot locate the selected map file, so its folder was not opened. {error}"
                    )
                })?;
            let folder = source
                .parent()
                .ok_or_else(|| format!("Map file has no parent folder: {}", source.display()))?
                .to_path_buf();
            (folder, "map")
        };
        self.reveal_folder(&folder, kind)
    }

    pub(super) fn reveal_folder(&mut self, folder: &Path, kind: &str) -> Result<(), String> {
        if !folder.is_dir() {
            return Err(format!(
                "The {kind} folder is missing or was moved: {}",
                folder.display()
            ));
        }
        let program = if cfg!(target_os = "macos") {
            "open"
        } else if cfg!(target_os = "windows") {
            "explorer.exe"
        } else {
            "xdg-open"
        };
        let _child = std::process::Command::new(program)
            .arg(folder)
            .spawn()
            .map_err(|error| format!("Cannot open {}: {error}", folder.display()))?;
        self.status = format!("Opened {kind} folder {}", folder.display());
        Ok(())
    }

    fn toggle_gameplay_saving(&mut self) -> Result<(), String> {
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        doc.set_saving(!doc.level().saving)?;
        self.status="Gameplay saves changed for this level. Disabling prevents checkpoint writes and Continue.".into();
        self.changed();

        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only project actions are handled here before the central dispatcher."
    )]
    pub(super) fn project_action(
        &mut self,
        action: Action,
        window: &sdl3::video::Window,
    ) -> Result<bool, String> {
        match action {
            Action::OpenProjectFolder => self.choose_project_folder(window, None),
            Action::OpenMapFile => self.choose_map_file(window)?,
            Action::OpenMapFolder => self.open_selected_map_folder()?,
            Action::Thumbnail => {
                self.refresh_thumbnail_preview();
                self.popup = Some(Popup::Thumbnail);
            }
            Action::ThumbnailChoose => self.choose_thumbnail(window)?,
            Action::ThumbnailRemove => {
                self.project_write()?.remove_thumbnail()?;
                self.refresh_thumbnail_preview();
                self.status = "Level image removed; the menu uses its fallback.".into();
            }
            Action::MapSaving => self.toggle_gameplay_saving()?,
            Action::MapCrosshair => {
                let doc = self.document.as_mut().ok_or("Open a project first")?;
                doc.set_crosshair(!doc.level().crosshair)?;
            }
            Action::Project => {
                if self.compile.is_some() {
                    return Err("Finish the build before project operations".into());
                }
                self.popup = Some(Popup::Project);
            }
            Action::ProjectField(field) => {
                self.open_project_field(field);
            }
            Action::ProjectMembers => {
                let doc = self.document.as_ref().ok_or("Open a project first.")?;
                self.popup = Some(Popup::ProjectMembers(Picker::new(doc)));
            }
            Action::ProjectPage(forward) => {
                if let Some(Popup::ProjectMembers(picker)) = &mut self.popup {
                    picker.page(forward);
                }
            }
            Action::ProjectFilter | Action::ProjectInput => {}
            Action::ProjectApply => self.apply_project_text(window)?,
            Action::ProjectEntry => {
                let doc = self.project_write()?;
                let entry_id = doc.level_id().to_string();
                let prior = doc.revision();
                doc.update_manifest("entry_level", &entry_id)?;
                self.status = if prior == doc.revision() {
                    "This is already the entry level."
                } else {
                    "Entry level saved."
                }
                .into();
            }
            Action::ProjectMenuEntryOnly => {
                let doc = self.project_write()?;
                doc.set_menu_entry_only(!doc.manifest().menu_entry_only)?;
                self.status = if doc.manifest().menu_entry_only {
                    "Explore opens the entry map; internal destinations remain available.".into()
                } else {
                    "Explore lists every project map.".into()
                };
            }
            Action::ProjectSelect(index) => {
                let doc = self.document.as_mut().ok_or("Open a project first")?;
                let id = doc
                    .level_ids()
                    .nth(index)
                    .ok_or("Unknown level")?
                    .to_string();
                self.switch_member(&id)?;
                self.viewport.frame_all();
            }
            Action::ProjectCheck => {
                self.save_for(OperationKind::Check)?;
                let doc = self.document.as_ref().ok_or("Open a project first")?;
                let job = CompileJob::operation(job::Operation::Check, doc.root(), doc.root());
                self.compile = Some(self.track_compiler_start(OperationKind::Check, job)?);
                self.status = "Checking complete project...".into();
                self.project_operation = Some(Operation::Check);
                self.popup = None;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn open_project_field(&mut self, field: Field) {
        let (value, error) = if field == Field::Export
            && let Some(retry) = &self.export_retry
        {
            (retry.path.display().to_string(), retry.error.clone())
        } else {
            (
                self.document
                    .as_ref()
                    .map_or_else(String::new, |doc| field.value(doc)),
                None,
            )
        };
        self.popup = Some(Popup::ProjectText {
            field,
            value,
            error,
        });
    }

    pub(super) const fn focus_project_input(&mut self) {
        if matches!(
            self.popup,
            Some(Popup::ProjectText {
                field: _,
                value: _,
                error: _
            })
        ) {
            self.ui_focus = Some(ui::ControlId::popup(Action::ProjectInput));
        }
    }

    fn apply_project_text(&mut self, window: &sdl3::video::Window) -> Result<(), String> {
        let Some(Popup::ProjectText {
            field,
            value,
            error: _,
        }) = &self.popup
        else {
            return Ok(());
        };
        let (edited_field, edited_value) = (*field, value.clone());
        let Err(message) = self.apply_project_value(edited_field, &edited_value, window) else {
            return Ok(());
        };
        self.project_field_error(edited_field, message)
    }

    pub(super) fn project_field_error(
        &mut self,
        edited_field: Field,
        message: String,
    ) -> Result<(), String> {
        if let Some(Popup::ProjectText {
            field: current,
            value: _,
            error,
        }) = &mut self.popup
            && *current == edited_field
        {
            crate::engine::logging::warn(&message);
            *error = Some(message);
            self.focus_project_input();
            Ok(())
        } else {
            Err(message)
        }
    }

    /// Check the open buffers without advancing any savepoint. Project
    /// operations validate their own input and stage it with dirty sources.
    pub(super) fn project_write(&mut self) -> Result<&mut super::document::Document, String> {
        self.project_with_assets().map(|(document, _)| document)
    }

    fn project_with_assets(
        &mut self,
    ) -> Result<
        (
            &mut super::document::Document,
            &crate::engine::assets::AssetCatalog,
        ),
        String,
    > {
        if self.compile.is_some() {
            return Err("Wait for the current operation before changing project files.".into());
        }
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        doc.validate_assets(&self.catalog)?;
        Ok((doc, &self.catalog))
    }

    fn apply_project_value(
        &mut self,
        field: Field,
        value: &str,
        window: &sdl3::video::Window,
    ) -> Result<(), String> {
        if field == Field::NewMap {
            self.choose_project_folder(window, Some(super::document::NewLevel::parse(value)?));
            return Ok(());
        }
        if field == Field::OpenFilePath {
            return self.open_map_file(PathBuf::from(value));
        }
        if field == Field::JsonDestination {
            return self.open_json_copy(Path::new(value));
        }
        if field == Field::Import {
            return self.choose_recovery_destination(PathBuf::from(value));
        }
        if field == Field::Destination {
            return self.start_project_recovery(value);
        }
        if field == Field::Export {
            return self.export_project(Path::new(value));
        }
        let (doc, catalog) = self.project_with_assets()?;
        let prior = doc.revision();
        match field {
            Field::Name
            | Field::Author
            | Field::Description
            | Field::LevelTitle
            | Field::LevelDescription
            | Field::Version => {
                doc.update_manifest(field.metadata_key()?, value)?;
            }
            Field::Transitions => {
                if doc.set_transitions(value)? {
                    let result = doc.save_all();
                    if let Err(error) = &result {
                        self.retain_operation_failure(OperationKind::Save, error.clone());
                    }
                    result?;
                    self.changed();
                }
            }
            Field::Thumbnail => doc.attach_thumbnail(Path::new(value))?,
            Field::AddLevel => {
                doc.add_level(value)?;
                self.reset_map_selection();
                self.changed();
                self.viewport.frame_all();
            }
            Field::ImportJson => {
                let _imported_id = doc.import_level(Path::new(value), catalog)?;
                self.reset_map_selection();
                self.changed();
                self.viewport.frame_all();
            }
            Field::NewMap
            | Field::Export
            | Field::Import
            | Field::Destination
            | Field::OpenFilePath
            | Field::JsonDestination => {
                return Err("Invalid project operation state".into());
            }
        }
        self.status = if self
            .document
            .as_ref()
            .is_some_and(|document| document.revision() == prior)
        {
            "No project changes to save."
        } else if self.package_session.is_some() {
            "Changed the open copy. Use Update to publish these edits to the package."
        } else {
            "Project changes saved."
        }
        .into();
        if field == Field::Thumbnail {
            self.refresh_thumbnail_preview();
            self.popup = Some(Popup::Thumbnail);
        } else {
            self.popup = Some(Popup::Project);
        }
        Ok(())
    }

    fn start_project_recovery(&mut self, value: &str) -> Result<(), String> {
        if self.compile.is_some() {
            return Err(
                "Finish or cancel the current operation before recovering a project.".into(),
            );
        }
        self.check_new_destination(Path::new(value))?;
        if self.player.is_some() {
            return Err("Stop the player in Project before recovering another project.".into());
        }
        if self.has_unsaved_changes() {
            if self.package_session.is_some() {
                return Err("Update the opened package before recovering another project. Your current edits are still open.".into());
            }
            self.save()?;
        }
        self.compile = Some(
            CompileJob::operation(
                job::Operation::Recover,
                self.project_import
                    .as_deref()
                    .ok_or("Choose a project package first")?,
                Path::new(value),
            )?
            .captured(self.document.as_ref()),
        );
        self.status = "Validating and recovering editable project...".into();
        self.project_operation = Some(Operation::Import);
        self.popup = None;
        Ok(())
    }

    fn export_project(&mut self, output: &Path) -> Result<(), String> {
        if output.extension().is_none_or(|ext| ext != "placesmap") {
            return Err("Choose an output filename ending in .placesmap.".into());
        }
        if self.package_session.is_some() {
            return Err("Use Update to rebuild the opened package. Recover its editable project to export elsewhere.".into());
        }
        self.save_for(OperationKind::Export)?;
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let job = CompileJob::operation(
            job::Operation::Export {
                expected_index: None,
            },
            doc.root(),
            output,
        );
        self.compile = Some(self.track_compiler_start(OperationKind::Export, job)?);
        self.status = "Exporting all levels and editable sources...".into();
        self.project_operation = Some(Operation::Export);
        self.popup = None;
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only text entry events are consumed by this modal."
    )]
    pub(super) fn project_text_event(
        &mut self,
        event: &Event,
        window: &sdl3::video::Window,
    ) -> bool {
        let focused = self.focused_action() == Some(Action::ProjectInput);
        let Some(Popup::ProjectText {
            field,
            value,
            error,
        }) = &mut self.popup
        else {
            return false;
        };
        match event {
            Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } if focused => {
                append_input(value, error, text);
            }
            Event::KeyDown {
                keycode: Some(key),
                keymod,
                repeat,
                timestamp: _,
                window_id: _,
                scancode: _,
                which: _,
                raw: _,
            } => match *key {
                Keycode::Tab => return false,
                Keycode::Escape if !repeat => {
                    self.popup = (*field != Field::NewMap).then_some(Popup::Project);
                }
                _ if !focused => return false,
                Keycode::Backspace => {
                    let _removed = value.pop();
                    *error = None;
                }
                Keycode::A if super::input::command(*keymod) => {
                    value.clear();
                    *error = None;
                }
                Keycode::V if super::input::command(*keymod) => {
                    if let Ok(context) = sdl3::init()
                        && let Ok(video) = context.video()
                        && let Ok(text) = video.clipboard().clipboard_text()
                    {
                        append_input(value, error, &text);
                    }
                }
                Keycode::Return if !repeat => {
                    let result = self.apply_project_text(window);
                    self.report(result);
                }
                _ => {}
            },
            _ => {}
        }
        // Mouse events must still reach visible Apply/Back/Close buttons.
        is_text_event(event)
    }
}

fn append_input(value: &mut String, error: &mut Option<String>, text: &str) {
    if value.len().saturating_add(text.len()) <= 4096 {
        value.push_str(text);
        *error = None;
    } else {
        *error = Some("Input exceeds 4096 bytes. Paste a shorter value.".into());
    }
}

const fn is_text_event(event: &Event) -> bool {
    matches!(
        event,
        Event::TextInput {
            timestamp: _,
            window_id: _,
            text: _
        } | Event::KeyDown {
            timestamp: _,
            window_id: _,
            keycode: _,
            scancode: _,
            keymod: _,
            repeat: _,
            which: _,
            raw: _
        } | Event::KeyUp {
            timestamp: _,
            window_id: _,
            keycode: _,
            scancode: _,
            keymod: _,
            repeat: _,
            which: _,
            raw: _
        }
    )
}

impl App {
    pub(super) fn refresh_thumbnail_preview(&mut self) {
        let result = self
            .document
            .as_ref()
            .ok_or_else(|| "Open a project first".to_string())
            .and_then(|doc| {
                doc.selected_thumbnail()
                    .map(|source| {
                        let bytes = crate::engine::project::read_bounded_file(
                            &doc.project().resolve(source)?,
                            crate::engine::package::project::MAX_THUMBNAIL_BYTES,
                        )?;
                        crate::engine::package::project::decode_thumbnail(&bytes)
                            .map(std::sync::Arc::new)
                    })
                    .transpose()
            });
        match result {
            Ok(image) => self.thumbnail_image = image,
            Err(error) => {
                self.thumbnail_image = None;
                self.status = format!("Image preview: {error}");
            }
        }
    }

    fn choose_recovery_destination(&mut self, source: PathBuf) -> Result<(), String> {
        let project_id = crate::engine::package::project::recovery_project_id(&source)?;
        let destination = source
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!("{project_id}-recovered"));
        self.project_import = Some(source);
        self.popup = Some(Popup::ProjectText {
            field: Field::Destination,
            value: destination.display().to_string(),
            error: None,
        });
        self.focus_project_input();
        Ok(())
    }

    fn open_json_copy(&mut self, path: &Path) -> Result<(), String> {
        let source = self
            .json_import
            .as_deref()
            .ok_or("Choose a JSON map first")?;
        self.check_new_destination(path)?;
        let document = crate::editor::Document::open_json_copy(source, path, &self.catalog)?;
        self.json_import = None;
        self.install_document(document);
        self.status = format!(
            "Copied the JSON map into a new project at {}",
            path.display()
        );
        Ok(())
    }

    fn choose_map_file(&mut self, window: &sdl3::video::Window) -> Result<(), String> {
        if self.dialog_open {
            return Ok(());
        }
        let sender = self.dialog_sender.clone();
        sdl3::dialog::show_open_file_dialog(
            &[sdl3::dialog::DialogFileFilter {
                name: "Places maps (JSON or .placesmap)",
                pattern: "json;placesmap",
            }],
            None::<&Path>,
            false,
            window,
            Box::new(move |result, _filter| {
                let _sent = sender.send((super::DialogPurpose::MapFile, result));
            }),
        )
        .map_err(|error| format!("File picker: {error}"))?;
        self.dialog_open = true;
        Ok(())
    }

    pub(super) fn open_map_file(&mut self, source: PathBuf) -> Result<(), String> {
        let extension = source
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or_default();
        if extension == "placesmap" {
            return self.open_package(&source);
        }
        if !extension.eq_ignore_ascii_case("json") {
            return Err("Choose a standalone .json or source-bearing .placesmap file".into());
        }
        self.choose_json_destination(source)
    }

    fn choose_json_destination(&mut self, source: PathBuf) -> Result<(), String> {
        let parent = crate::engine::paths::user()?.projects();
        let stem = source.file_stem().ok_or("Choose a named JSON map")?;
        let destination = parent.join(format!("{}-project", stem.to_string_lossy()));
        self.json_import = Some(source);
        self.popup = Some(Popup::ProjectText {
            field: Field::JsonDestination,
            value: destination.display().to_string(),
            error: None,
        });
        self.focus_project_input();
        Ok(())
    }

    fn choose_thumbnail(&mut self, window: &sdl3::video::Window) -> Result<(), String> {
        if self.dialog_open {
            return Ok(());
        }
        let sender = self.dialog_sender.clone();
        sdl3::dialog::show_open_file_dialog(
            &[sdl3::dialog::DialogFileFilter {
                name: "Level PNG image (16:9)",
                pattern: "png",
            }],
            None::<&Path>,
            false,
            window,
            Box::new(move |result, _filter| {
                let _sent = sender.send((super::DialogPurpose::Thumbnail, result));
            }),
        )
        .map_err(|error| error.to_string())?;
        self.dialog_open = true;
        Ok(())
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
        self.install_document(document);
        self.viewport.frame_all();
        self.status = format!("Created {name}. Add geometry or props; click values to edit.");
        Ok(())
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
}
