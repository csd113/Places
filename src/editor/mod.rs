//! Native basic authoring application. Engine data, geometry and rendering are
//! shared; documents, history, panels and child-process lifetimes belong here.

mod actions;
mod asset_actions;
mod audio_preview;
mod authoring;
mod bakes;
mod behavior;
mod browser;
mod cinematics;
mod component_actions;
mod construction;
pub mod document;
mod dragging;
mod ducts;
mod electrical_panel;
mod elevators;
mod escalators;
mod flicker;
mod focus;
mod game_modes;
mod gameplay_actions;
mod geometry_actions;
mod input;
mod layout;
mod lighting;
mod navigation;
mod operation_feedback;
mod package_session;
mod performance;
mod play_here;
pub mod process;
#[doc(hidden)]
pub mod profiling;
mod projects;
mod railings;
mod reuse;
pub mod safety;
mod safety_actions;
mod scripting;
mod selection;
mod signs;
mod stairs;
mod templates;
mod test_prepare;
mod test_session;
mod transform;
mod ui;
mod verification;
mod viewport;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use crate::engine::{assets, logging, paths};
use document::{Document, ObjectId};
use process::{CompileJob, ToolPaths};
use sdl3::dialog::DialogError;
use viewport::Viewport;

use actions::Popup;

enum DialogPurpose {
    Project(Option<document::NewLevel>),
    MapFile,
    Thumbnail,
    BuildLog(std::sync::Arc<str>),
}
type DialogResult = (DialogPurpose, Result<Vec<PathBuf>, DialogError>);

struct ViewOptions {
    grid: bool,
    snap: bool,
    simple: bool,
}

struct Capture {
    directory: PathBuf,
    index: u16,
    pending: bool,
}

impl Capture {
    fn new(directory: PathBuf) -> Result<Self, String> {
        if !directory.is_dir() {
            return Err("Capture directory must already exist".into());
        }
        Ok(Self {
            directory,
            index: 0,
            pending: false,
        })
    }
}

struct App {
    capture: Option<Capture>,
    document: Option<Document>,
    viewport: Viewport,
    tools: ToolPaths,
    catalog: assets::AssetCatalog,
    compile: Option<CompileJob>,
    play_floor_pick: bool,
    escalator: Option<escalators::Draft>,
    project_operation: Option<projects::Operation>,
    project_import: Option<PathBuf>,
    json_import: Option<PathBuf>,
    package_session: Option<projects::PackageSession>,
    sign_artwork: usize,
    selected: Option<ObjectId>,
    translation: Option<dragging::Translation>,
    placement: Option<construction::Placement>,
    elevators: elevators::State,
    wall_drag: Option<construction::WallDrag>,
    focus: focus::Focus,
    status: String,
    operation_failure: Option<operation_feedback::Failure>,
    export_retry: Option<projects::ExportRetry>,
    ui_focus: Option<ui::ControlId>,
    ui_return_focus: Option<ui::ControlId>,
    dock: ui::dock::State,
    thumbnail_image: Option<std::sync::Arc<crate::engine::materials::RawImage>>,
    view: ViewOptions,
    navigation: navigation::Inspection,
    step: f32,
    object_scroll: usize,
    object_query: String,
    browser: browser::Browser,
    bakes: bakes::Planner,
    bake_preferences: bakes::Preferences,
    sound_cues: Vec<String>,
    preview_audio: crate::engine::audio::AudioSystem,
    audio_capture: Option<crate::game::audio::Capture>,
    sound_preview_until: Option<std::time::Instant>,
    popup: Option<Popup>,
    mode_presets: Vec<game_modes::Preset>,
    script_feedback: String,
    behavior: Option<behavior::Draft>,
    cinematics: Option<cinematics::Draft>,
    template: Option<templates::Draft>,
    flicker: Option<flicker::Draft>,
    lighting: lighting::Draft,
    component_selection: component_actions::Selection,
    safety_report: Option<safety::SafetyReport>,
    safety_job: Option<Receiver<(serde_json::Value, safety::SafetyReport)>>,
    safety_index: usize,
    safety_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    safety_choices: std::collections::BTreeSet<usize>,
    safety_preview: Option<(serde_json::Value, serde_json::Value, String)>,
    opening_rect: Option<[f32; 4]>,
    dialog_open: bool,
    dialog_sender: Sender<DialogResult>,
    dialog_receiver: Receiver<DialogResult>,
    closing: bool,
}

impl App {
    const fn focused_action(&self) -> Option<ui::Action> {
        match self.ui_focus {
            Some(id) => Some(id.action),
            None => None,
        }
    }
    fn load(&mut self, path: &Path) -> Result<(), String> {
        let document = Document::open_with_recovery(path)?;
        self.install_document(document);
        Ok(())
    }

    fn install_document(&mut self, document: Document) {
        self.package_session = None;
        self.operation_failure = None;
        self.export_retry = None;
        self.play_floor_pick = false;
        self.escalator = None;
        self.lighting = lighting::Draft::default();
        self.bakes.invalidate();
        self.bakes.last_members.clear();
        self.preview_audio.clear_world();
        self.sound_preview_until = None;
        self.invalidate_navigation();
        self.focus = focus::Focus::default();
        self.reset_map_selection();
        self.viewport.set_focus(self.focus.clone());
        self.viewport.rebuild(document.level());
        self.viewport.frame_next_preview();
        self.document = Some(document);
        self.placement = None;
        self.wall_drag = None;
        self.cancel_safety();
        self.safety_choices.clear();
        self.safety_preview = None;
        self.safety_report = None;
        self.safety_index = 0;
        self.opening_rect = None;
        self.viewport.highlight(None, &[]);
        self.selected = None;
        self.viewport.select(None);
        self.object_scroll = 0;
        self.object_query.clear();
        self.status = self.document.as_ref().map_or_else(
            || "Opened project".into(),
            |doc| {
                doc.recovery_notice()
                    .map_or_else(|| format!("Opened {}", doc.editor_title()), str::to_owned)
            },
        );
    }

    // Object indices and authoring drafts belong to one map identity. Layer
    // visibility is a session preference, but isolation never crosses maps.
    fn reset_map_selection(&mut self) {
        self.focus.isolated = None;
        self.selected = None;
        self.object_scroll = 0;
        self.object_query.clear();
        self.ui_focus = None;
        self.ui_return_focus = None;
        self.popup = None;
        self.translation = None;
        self.elevators = elevators::State::default();
        self.placement = None;
        self.wall_drag = None;
        self.behavior = None;
        self.cinematics = None;
        self.template = None;
        self.flicker = None;
        self.component_selection = component_actions::Selection::default();
        self.lighting = lighting::Draft::default();
        self.preview_audio.clear_world();
        self.sound_preview_until = None;
    }

    fn changed(&mut self) {
        self.play_floor_pick = false;
        self.escalator = None;
        self.lighting.preview_off = false;
        self.lighting.painting = false;
        self.viewport.set_focus(self.focus.clone());
        self.invalidate_navigation();
        self.bakes.invalidate();
        self.cancel_safety();
        self.safety_choices.clear();
        self.safety_preview = None;
        self.safety_report = None;
        self.safety_index = 0;
        self.opening_rect = None;
        self.viewport.highlight(None, &[]);
        if let Some(document) = &self.document {
            self.viewport.rebuild(document.level());
        }
        self.viewport.select(self.selected);
    }

    fn report(&mut self, result: Result<(), String>) {
        if let Err(error) = result {
            logging::warn(&error);
            self.retain_operation_failure(operation_feedback::Kind::Operation, error.clone());
            self.status = error;
        }
    }

    fn visible_status(&self) -> std::borrow::Cow<'_, str> {
        self.viewport.status_text(&self.status)
    }

    fn has_unsaved_changes(&self) -> bool {
        self.document.as_ref().is_some_and(|doc| {
            doc.is_dirty() || (self.package_session.is_some() && doc.published_edits)
        })
    }

    fn save(&mut self) -> Result<(), String> {
        self.save_for(operation_feedback::Kind::Save)
    }

    fn save_for(&mut self, operation: operation_feedback::Kind) -> Result<(), String> {
        let result = self.save_sources();
        match &result {
            Ok(()) => self.clear_operation_failure(operation_feedback::Kind::Save),
            Err(error) => {
                let message = if operation == operation_feedback::Kind::Save {
                    error.clone()
                } else {
                    format!(
                        "Saving source files failed. {} did not start.\n{error}",
                        operation.label()
                    )
                };
                self.retain_operation_failure(operation, message);
            }
        }
        result
    }

    fn save_sources(&mut self) -> Result<(), String> {
        if self.compile.is_some() {
            return Err("Wait for the current build or cancel it before saving again. New edits remain in memory.".into());
        }
        let document = self.document.as_mut().ok_or("Open a project first")?;
        document.validate_assets(&self.catalog)?;
        document.save_all()?;
        self.status = format!("Saved {}", document.manifest().name);
        Ok(())
    }

    fn load_initial(
        &mut self,
        project: Option<PathBuf>,
        new: bool,
        level: Option<String>,
    ) -> Result<(), String> {
        if let Some(path) = project {
            if new {
                self.create_project(&path)?;
            } else {
                self.load(&path)?;
            }
            if let Some(selected_level) = level {
                if let Some(document) = &mut self.document {
                    document.select_level(&selected_level)?;
                }
                self.changed();
            }
        }

        Ok(())
    }

    fn capture_frame(&mut self) {
        if self.viewport.is_preparing() {
            return;
        }
        if let Some(capture) = &mut self.capture
            && capture.pending
        {
            capture.pending = false;
            capture.index = capture.index.saturating_add(1);
            let path = capture
                .directory
                .join(format!("editor-{:03}.png", capture.index));
            let result = self.viewport.capture(&path);
            self.report(result);
        }
    }

    fn update_window(&self, window: &sdl3::video::Window, video: &sdl3::VideoSubsystem) {
        let wants_text = (matches!(self.popup, Some(Popup::SceneSearch(_)))
            && self.focused_action() == Some(ui::Action::SceneSearch))
            || self.focused_action() == Some(ui::Action::ProjectInput)
            || (self.browser_page().is_some() && self.dock.search)
            || matches!(self.popup, Some(Popup::Stairs(_)))
            || matches!(
                self.popup,
                Some(
                    Popup::Template
                        | Popup::Flicker
                        | Popup::Behavior
                        | Popup::Cinematics
                        | Popup::Number {
                            field: _,
                            value: _,
                            touched: _,
                            error: _
                        }
                        | Popup::ComponentText {
                            field: _,
                            value: _,
                            page: _,
                            error: _
                        }
                        | Popup::ScriptEdit {
                            path: _,
                            cursor: _,
                            scroll: _,
                            all: _
                        }
                        | Popup::Transform(_)
                        | Popup::Reuse(_)
                        | Popup::AuthoringForm(_)
                )
            );
        let text_input = video.text_input();
        if text_input.is_active(window) != wants_text {
            if wants_text {
                text_input.start(window);
            } else {
                text_input.stop(window);
            }
        }
        let title = self.document.as_ref().map_or_else(
            || "Places - Editor".into(),
            |d| {
                format!(
                    "{}{} - Places Editor",
                    d.editor_title(),
                    if d.is_dirty() { " *" } else { "" }
                )
            },
        );
        let _title = window.set_title(&title);
    }

    fn draw(&mut self, window: &sdl3::video::Window) -> bool {
        let browser_images = self.browser_images();
        let (mut vertices, _hits) = ui::build(self);
        let images = if matches!(self.popup, Some(Popup::Thumbnail)) {
            self.thumbnail_image
                .iter()
                .map(|image| crate::engine::render::UiImage {
                    bounds: self
                        .viewport
                        .layout()
                        .rect([112.0, 86.0, 256.0, 144.0], true),
                    image: std::sync::Arc::clone(image),
                })
                .collect()
        } else {
            browser_images
        };
        self.viewport.set_ui_images(images);
        let workspace = (!self.runtime_active() && !self.runtime_preparing())
            .then(|| self.viewport.layout().viewport());
        let grid_floor = (workspace.is_some() && self.view.grid).then(|| self.placement_floor());
        let activity = self
            .compile
            .as_ref()
            .and_then(process::CompileJob::activity)
            .zip(self.document.as_ref())
            .filter(|(live, doc)| doc.matches_bake(&live.level, &live.hash))
            .map(|(live, doc)| viewport::BakeOverlay {
                live,
                level: doc.level(),
                focus: &self.focus,
            });
        let presented = self.viewport.draw(
            window,
            &mut vertices,
            &mut self.preview_audio,
            workspace,
            grid_floor,
            activity,
        );
        if let Some(capture) = &mut self.audio_capture {
            capture.drain(&mut self.preview_audio);
        }
        presented
    }

    fn poll_background(&mut self) {
        if !self.runtime_active() {
            self.update_audio_preview();
        }
        self.poll_jobs();
        self.poll_runtime();
        self.bakes.poll();
        self.poll_safety();
        self.poll_navigation();
    }

    fn dialogs(&mut self) {
        while let Ok((purpose, selection)) = self.dialog_receiver.try_recv() {
            self.dialog_open = false;
            if let DialogPurpose::BuildLog(report) = &purpose {
                self.finish_build_log(report, selection);
                continue;
            }
            match selection {
                Ok(paths) => {
                    if let Some(path) = paths.first() {
                        let result = match purpose {
                            DialogPurpose::Project(Some(level)) => {
                                if let Err(message) = self
                                    .new_project_parent(path)
                                    .and_then(|parent| level.check_folder(&parent))
                                {
                                    self.project_field_error(projects::Field::NewMap, message)
                                } else {
                                    self.popup = None;
                                    self.request(actions::Pending::New(path.clone(), level));
                                    Ok(())
                                }
                            }
                            DialogPurpose::Project(None) => self.load(path),
                            DialogPurpose::MapFile => self.open_map_file(path.clone()),
                            DialogPurpose::Thumbnail => self
                                .document
                                .as_mut()
                                .ok_or_else(|| "Open a project first".to_owned())
                                .and_then(|document| document.attach_thumbnail(path))
                                .map(|()| self.refresh_thumbnail_preview()),
                            DialogPurpose::BuildLog(_) => continue,
                        };
                        self.report(result);
                    }
                }
                Err(error) => self.report(Err(format!("File picker: {error}"))),
            }
            self.focus_project_input();
        }
    }
}

#[derive(Default)]
struct Options {
    notify_ready: bool,
    project: Option<PathBuf>,
    new: bool,
    level: Option<String>,
    compiler: Option<PathBuf>,
    game: Option<PathBuf>,
    asset_root: Option<PathBuf>,
    capture_dir: Option<PathBuf>,
    verify_script: Option<PathBuf>,
    performance_test: bool,
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Option<Options>, String> {
    let mut options = Options::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--notify-ready" => options.notify_ready = true,
            "--help" | "-h" => {
                use std::io::Write;
                let _written = writeln!(
                    std::io::stdout(),
                    "places-editor [PROJECT] [--new PROJECT] [--level ID] [--compiler PATH] [--game PATH] [--asset-root PATH] [--notify-ready] [--performance-test]\nplaces-editor --debug profile|responsiveness <project>\nplaces-editor --debug document-session|preview-audit <project> <level>\nNative project editor. Built-in assets only. See docs/EDITOR.md in the application package or source checkout for controls."
                );
                return Ok(None);
            }
            "--performance-test" => options.performance_test = true,
            "--new" => {
                options.new = true;
                options.project = Some(PathBuf::from(
                    args.next().ok_or("--new needs a new project directory")?,
                ));
            }
            "--level" => {
                options.level = Some(args.next().ok_or("--level needs an exact level ID")?);
            }
            "--compiler" => {
                options.compiler =
                    Some(PathBuf::from(args.next().ok_or("--compiler needs a path")?));
            }
            "--game" => {
                options.game = Some(PathBuf::from(args.next().ok_or("--game needs a path")?));
            }
            "--verify-script" => {
                options.verify_script = Some(PathBuf::from(
                    args.next()
                        .ok_or("--verify-script needs a native verification script")?,
                ));
            }
            "--capture-dir" => {
                options.capture_dir = Some(PathBuf::from(
                    args.next()
                        .ok_or("--capture-dir needs an existing directory")?,
                ));
            }
            "--asset-root" => {
                options.asset_root = Some(PathBuf::from(
                    args.next().ok_or("--asset-root needs a path")?,
                ));
            }
            _ if !arg.starts_with('-') && options.project.is_none() => {
                options.project = Some(PathBuf::from(arg));
            }
            _ => return Err(format!("Unknown editor argument: {arg}")),
        }
    }
    Ok(Some(options))
}

fn configured_tools(options: &Options) -> Result<ToolPaths, String> {
    let mut tools = ToolPaths::discover()?;
    if let Some(path) = &options.compiler {
        tools.set_compiler(path)?;
    }
    if let Some(path) = &options.game {
        tools.set_game(path)?;
    }
    Ok(tools)
}

fn editor_window(video: &sdl3::VideoSubsystem) -> Result<sdl3::video::Window, String> {
    let mut window = video
        .window("Places - Editor", 1440, 816)
        .position_centered()
        .resizable()
        .high_pixel_density()
        .build()
        .map_err(|error| error.to_string())?;
    let _minimum = window.set_minimum_size(960, 544);
    Ok(window)
}

fn create_app(
    window: &sdl3::video::Window,
    sdl: &sdl3::Sdl,
    tools: ToolPaths,
    capture_dir: Option<PathBuf>,
    performance_test: bool,
    startup_audio: &mut audio_preview::StartupAudio,
    pump: &mut impl FnMut() -> Result<(), String>,
) -> Result<App, String> {
    let viewport = Viewport::new(window, performance_test, pump)?;
    let (dialog_sender, dialog_receiver) = mpsc::channel();
    let capture = capture_dir.map(Capture::new).transpose()?;
    let catalog = assets::AssetCatalog::load_default();
    let browser = browser::Browser::new(&catalog);
    pump()?;
    let sound_cues = crate::engine::audio::AudioCatalog::load(startup_audio.asset_root())?
        .cue_ids()
        .filter(|cue| *cue != "ambience_hvac")
        .map(str::to_string)
        .collect();
    let preview_audio = startup_audio.finish(sdl, pump)?;
    let app = App {
        capture,
        document: None,
        viewport,
        tools,
        catalog,
        browser,
        bakes: bakes::Planner::default(),
        bake_preferences: bakes::Preferences::load(),
        compile: None,
        mode_presets: Vec::new(),
        play_floor_pick: false,
        escalator: None,
        project_operation: None,
        project_import: None,
        json_import: None,
        package_session: None,
        sign_artwork: 0,
        selected: None,
        translation: None,
        placement: None,
        elevators: elevators::State::default(),
        wall_drag: None,
        focus: focus::Focus::default(),
        ui_focus: None,
        ui_return_focus: None,
        dock: ui::dock::State::default(),
        thumbnail_image: None,
        status: "Open a project folder, JSON map, or .placesmap with editable sources.".into(),
        operation_failure: None,
        export_retry: None,
        view: ViewOptions {
            grid: true,
            snap: true,
            simple: true,
        },
        navigation: navigation::Inspection::default(),
        step: 0.25,
        object_scroll: 0,
        object_query: String::new(),
        sound_cues,
        preview_audio,
        audio_capture: crate::game::audio::Capture::new(),
        sound_preview_until: None,
        popup: None,
        script_feedback: String::new(),
        behavior: None,
        cinematics: None,
        template: None,
        flicker: None,
        lighting: lighting::Draft::default(),
        component_selection: component_actions::Selection::default(),
        safety_report: None,
        safety_job: None,
        safety_index: 0,
        safety_cancel: None,
        safety_choices: std::collections::BTreeSet::new(),
        safety_preview: None,
        opening_rect: None,
        dialog_open: false,
        dialog_sender,
        dialog_receiver,
        closing: false,
    };
    Ok(app)
}

fn sync_test_pointer(sdl: &sdl3::Sdl, window: &sdl3::video::Window, active: bool) {
    let capture = active && window.has_input_focus();
    let mouse = sdl.mouse();
    if mouse.relative_mouse_mode(window) != capture {
        mouse.set_relative_mouse_mode(window, capture);
        mouse.show_cursor(!capture);
    }
}

fn retire_app(mut app: App, events: &mut sdl3::EventPump, trace: &mut performance::FrameTrace) {
    trace.stage("shutdown_requested");
    while !app.viewport.retire_startup_pipelines() {
        let _closing_events = trace.bootstrap_pump(events);
        std::thread::sleep(Duration::from_millis(16));
    }
    drop(app);
    trace.stage("shutdown_complete");
}

fn create_pumped_app(
    window: &sdl3::video::Window,
    sdl: &sdl3::Sdl,
    tools: ToolPaths,
    capture_dir: Option<PathBuf>,
    performance_test: bool,
    events: &mut sdl3::EventPump,
    trace: &mut performance::FrameTrace,
) -> Result<Option<App>, String> {
    let mut startup_audio = audio_preview::StartupAudio::start(paths::assets()?);
    let mut cancelled = false;
    let created = create_app(
        window,
        sdl,
        tools,
        capture_dir,
        performance_test,
        &mut startup_audio,
        &mut || {
            if trace.bootstrap_pump(events) {
                Ok(())
            } else {
                cancelled = true;
                Err("Editor startup cancelled".into())
            }
        },
    );
    match created {
        Ok(app) => Ok(Some(app)),
        Err(error) => {
            startup_audio.cancel_and_retire(|| {
                let _closing_events = trace.bootstrap_pump(events);
            });
            if cancelled {
                trace.stage("shutdown_complete");
                Ok(None)
            } else {
                Err(error)
            }
        }
    }
}

fn application(options: Options) -> Result<(), String> {
    if options.notify_ready {
        logging::diagnostics_to_stderr();
    }
    let mut trace = performance::FrameTrace::new(options.performance_test);
    let mut startup = crate::engine::perf::loading::StageTimer::new("editor-bootstrap");
    let mut verification = options
        .verify_script
        .as_deref()
        .map(verification::Verification::from_path)
        .transpose()?;
    if let Some(root) = &options.asset_root {
        paths::configure_assets(root)?;
    }
    assets::validate_installation()?;
    startup.step("assets-validated");
    let _user = paths::initialize_user()?;
    let tools = configured_tools(&options)?;
    let sdl = crate::engine::runtime::init_desktop()?;
    let video = sdl.video().map_err(|e| e.to_string())?;
    let mut window = editor_window(&video)?;
    startup.step("paths-tools-window");
    trace.stage("window_ready");
    trace.context(&window);
    let mut events = sdl.event_pump().map_err(|e| e.to_string())?;
    if !trace.bootstrap_pump(&mut events) {
        return Ok(());
    }
    let Some(mut app) = create_pumped_app(
        &window,
        &sdl,
        tools,
        options.capture_dir,
        options.performance_test,
        &mut events,
        &mut trace,
    )?
    else {
        return Ok(());
    };
    startup.step("app-renderer-audio");
    trace.stage("editor_app_ready");
    if !trace.bootstrap_pump(&mut events) {
        return Ok(());
    }
    app.load_initial(options.project, options.new, options.level)?;
    startup.step("project-open-request");
    trace.stage("editor_project_requested");
    if options.notify_ready {
        use std::io::Write as _;
        // The game waits for this one line before exiting. Losing the reader
        // does not prevent the standalone editor from running.
        let mut output = std::io::stdout().lock();
        let _sent = output.write_all(b"ready\n").and_then(|()| output.flush());
    }
    let mut outcome = Ok(());
    while !app.closing {
        trace.pump(&app.viewport, &window);
        for event in events.poll_iter() {
            let (_, hits) = ui::build(&app);
            app.event(&event, &window, &hits);
        }
        if (app.popup.is_some()
            && !matches!(
                app.popup,
                Some(Popup::Safety {
                    index: _,
                    preview: true
                })
            ))
            || app.dialog_open
        {
            app.viewport.cancel_navigation();
        }
        app.dialogs();
        app.poll_background();
        sync_test_pointer(&sdl, &window, app.runtime_active());
        app.update_window(&window, &video);
        app.viewport.sync_window(&window);
        let presented = app.draw(&window);
        trace.present(&app.viewport, &window, presented);
        app.capture_frame();
        if let Some(driver) = &mut verification
            && let Err(error) = driver.advance(&mut app, &mut window)
        {
            outcome = Err(error);
            break;
        }
        if !options.performance_test {
            std::thread::sleep(Duration::from_millis(16));
        }
    }
    app.stop_runtime();
    sdl.mouse().set_relative_mouse_mode(&window, false);
    sdl.mouse().show_cursor(true);
    retire_app(app, &mut events, &mut trace);
    outcome
}

/// Starts the separate native editor application.
#[must_use = "use the editor exit status to report success or failure"]
pub fn run() -> std::process::ExitCode {
    let mut args = std::env::args().skip(1).peekable();
    let outcome = if args.next_if(|argument| argument == "--debug").is_some() {
        profiling::debug_cli(&args.collect::<Vec<_>>())
    } else {
        options(args).and_then(|value| value.map_or(Ok(()), application))
    };
    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            logging::warn(format!("Editor: {error}"));
            std::process::ExitCode::FAILURE
        }
    }
}
