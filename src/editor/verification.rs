//! Explicit, bounded native acceptance scripts drive the ordinary editor input.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sdl3::event::{Event, WindowEvent};
use sdl3::keyboard::{Keycode, Mod};
use sdl3::mouse::{MouseButton, MouseState};
use sdl3::video::Window;
use serde::Deserialize;

use super::{App, ui};
use crate::engine::project::read_bounded_file;
use crate::engine::render::DrawableSize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    output: PathBuf,
    actions: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    #[serde(default)]
    delay_ms: u64,
    action: Action,
}

/// A selector describes a visible control, with optional preconditions copied
/// from a checkpoint. None of these identifiers are document mutations.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: String,
    target: Option<String>,
    draft: Option<String>,
    selection: Option<String>,
    revision: Option<u64>,
    project: Option<PathBuf>,
    member: Option<String>,
}

impl Request {
    fn resolve(&self, app: &App) -> Result<[f32; 2], String> {
        let doc = app.document.as_ref();
        if app.dialog_open {
            return Err("A native file dialog owns input.".into());
        }
        if self
            .project
            .as_deref()
            .is_some_and(|root| doc.is_none_or(|d| d.root() != root))
            || self
                .member
                .as_deref()
                .is_some_and(|level| doc.is_none_or(|d| d.level_id() != level))
            || self
                .revision
                .is_some_and(|base| doc.is_none_or(|d| d.revision().sequence() != base))
            || self.selection.as_deref().is_some_and(|target| {
                app.selected
                    .and_then(|id| ui::object_target(app, id))
                    .as_deref()
                    != Some(target)
            })
        {
            return Err(format!(
                "Stale project, level, revision or selection for {}",
                self.action
            ));
        }
        if let Some(key) = &self.draft {
            let context = draft_context(app);
            if context
                .as_ref()
                .and_then(|draft| draft.get("key")?.as_str())
                != Some(key.as_str())
            {
                return Err(format!("The active draft changed for {}", self.action));
            }
        }
        let controls = &app.chrome.controls;
        let mut candidates = controls.iter().filter(|hit| {
            let named = self.action == hit.action.command() || self.action == hit.id.key();
            named
                && self
                    .target
                    .as_ref()
                    .is_none_or(|key| hit.target(app).as_ref() == Some(key))
        });
        let control = candidates.next().ok_or_else(|| {
            format!(
                "Control {} is hidden or its target has changed",
                self.action
            )
        })?;
        if candidates.next().is_some() {
            return Err(format!(
                "Ambiguous action {}. Specify its visible id and target.",
                self.action
            ));
        }
        if let Some(reason) = control.reason(app) {
            return Err(format!("{} is disabled. {reason}", control.label));
        }
        let point = control.center();
        if controls
            .iter()
            .rev()
            .find(|hit| hit.contains(point))
            .is_none_or(|hit| !std::ptr::eq(hit, control))
        {
            return Err(format!("{} is covered by another control.", control.label));
        }
        Ok(point)
    }

    fn valid(&self) -> bool {
        let valid = |text: &str| {
            !text.is_empty() && text.len() <= 512 && !text.chars().any(char::is_control)
        };
        valid(&self.action)
            && self.target.as_deref().is_none_or(valid)
            && self.draft.as_deref().is_none_or(valid)
            && self.member.as_deref().is_none_or(valid)
            && self.selection.as_deref().is_none_or(valid)
            && self.project.as_deref().is_none_or(Path::is_absolute)
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    /// Resolve unambiguously against the last visible native frame, then click.
    Control(Request),
    /// Positions only the editor camera; subsequent controls still use ordinary input.
    Camera {
        eye: [f32; 3],
        yaw: f32,
        pitch: f32,
    },
    ScrollView {
        lines: i16,
    },
    ScrollScene {
        lines: i16,
    },
    Click {
        x: f32,
        y: f32,
    },
    /// Projects a world point, then sends the same click as a user.
    WorldClick {
        position: [f32; 3],
    },
    WorldPointer {
        position: [f32; 3],
        pressed: Option<bool>,
    },
    Key {
        key: String,
        #[serde(default)]
        command: bool,
        #[serde(default)]
        shift: bool,
        #[serde(default)]
        pressed: Option<bool>,
        #[serde(default)]
        repeat: bool,
    },
    /// Places a short subtitle or guidance panel over a real Quick Test death.
    RespawnSpeech {
        modal: bool,
    },
    Mouse {
        button: String,
        pressed: bool,
        x: f32,
        y: f32,
    },
    Motion {
        x: f32,
        y: f32,
        xrel: f32,
        yrel: f32,
    },
    Text {
        text: String,
    },
    Capture {
        name: String,
    },
    Checkpoint {
        name: String,
    },
    WaitIdle,
    /// Waits for private nonfinal preparation, then requires an embedded session.
    WaitTest,
    /// Sends the same loss-of-focus event the native window receives.
    FocusLost,
    Focus,
    Resize {
        width: u16,
        height: u16,
    },
    Close,
}

pub(super) struct Verification {
    script: Script,
    next: usize,
    completed: Instant,
    waiting: Option<Instant>,
    failure: Option<String>,
}

impl Verification {
    pub(super) fn from_path(path: &Path) -> Result<Self, String> {
        let bytes = read_bounded_file(path, 65_536)?;
        let mut script: Script =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        if !script.output.is_absolute() || script.actions.is_empty() || script.actions.len() > 256 {
            return Err(
                "Verification needs an absolute output directory and 1..=256 actions".into(),
            );
        }
        for step in &script.actions {
            if step.delay_ms > 30_000 {
                return Err("Verification delay exceeds 30 seconds".into());
            }
            validate(&step.action)?;
        }
        fs::create_dir_all(&script.output).map_err(|error| error.to_string())?;
        script.output = fs::canonicalize(&script.output).map_err(|error| error.to_string())?;
        Ok(Self {
            script,
            next: 0,
            completed: Instant::now(),
            waiting: None,
            failure: None,
        })
    }

    /// Call after polling jobs and successfully drawing the frame. Failures
    /// first cancel/reap owned tools through the ordinary application job loop.
    pub(super) fn advance(&mut self, app: &mut App, window: &mut Window) -> Result<(), String> {
        if self.failure.is_some() {
            if let Some(job) = &mut app.compile {
                job.cancel();
            }
            if app.compile.is_none() {
                return Err(self
                    .failure
                    .take()
                    .unwrap_or_else(|| "Verification failed".into()));
            }
            return Ok(());
        }
        let Some(step) = self.script.actions.get(self.next) else {
            return Ok(());
        };
        if self.completed.elapsed() < Duration::from_millis(step.delay_ms) {
            return Ok(());
        }
        if (matches!(step.action, Action::WaitIdle) && busy(app))
            || (matches!(step.action, Action::WaitTest) && app.runtime_preparing())
        {
            let began = self.waiting.get_or_insert_with(Instant::now);
            if began.elapsed() >= Duration::from_secs(600) {
                self.failure = Some(format!(
                    "Verification action {} timed out waiting for idle",
                    self.next
                ));
            }
            return Ok(());
        }
        let started = Instant::now();
        if let Err(error) = self.apply(app, window) {
            self.failure = Some(format!("Verification action {}: {error}", self.next));
            return Ok(());
        }
        let timing = serde_json::json!({"step":self.next,"handler_ms":started.elapsed().as_secs_f64()*1_000.0_f64,"wait_ms":self.waiting.map(|start|start.elapsed().as_secs_f64()*1_000.0_f64)});
        let mut timings = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.script.output.join("timings.jsonl"))
            .map_err(|error| error.to_string())?;
        writeln!(timings, "{timing}").map_err(|error| error.to_string())?;
        self.next = self.next.saturating_add(1);
        self.completed = Instant::now();
        self.waiting = None;
        Ok(())
    }

    fn apply(&self, app: &mut App, window: &mut Window) -> Result<(), String> {
        let step = self
            .script
            .actions
            .get(self.next)
            .ok_or("Missing verification action")?;
        match &step.action {
            Action::WorldClick { position } => {
                let point = app
                    .viewport
                    .project(glam::Vec3::from_array(*position))
                    .ok_or("World click is outside the visible scene viewport")?;
                exposed_scene(app, point)?;
                click(app, window, point)?;
            }
            Action::WorldPointer { position, pressed } => {
                self.world_pointer(app, window, *position, *pressed)?;
            }
            Action::ScrollScene { lines } => scroll_scene(app, window, *lines, false)?,
            Action::Camera { eye, yaw, pitch } => {
                app.viewport.verification_view(*eye, *yaw, *pitch)?;
                app.invalidate_chrome();
            }
            Action::ScrollView { lines } => scroll_scene(app, window, *lines, true)?,
            Action::Control(request) => {
                let point = request.resolve(app)?;
                click(app, window, point)?;
            }
            Action::Click { x, y } => click(app, window, [*x, *y])?,
            Action::Mouse {
                button,
                pressed,
                x,
                y,
            } => mouse(app, window, mouse_button(button)?, *pressed, [*x, *y])?,
            Action::Motion { x, y, xrel, yrel } => {
                move_pointer(app, window, [*x, *y], [*xrel, *yrel])?;
            }
            Action::Key {
                key,
                command,
                shift,
                pressed,
                repeat,
            } => scripted_key(app, window, key, *command, *shift, *pressed, *repeat)?,
            Action::RespawnSpeech { modal } => app.viewport.verification_respawn_speech(*modal)?,
            Action::Text { text } => dispatch(
                app,
                window,
                &Event::TextInput {
                    timestamp: 0,
                    window_id: window.id(),
                    text: text.clone(),
                },
            ),
            Action::Capture { name } => {
                app.viewport
                    .capture(&self.script.output.join(format!("{name}.png")))?;
            }
            Action::Checkpoint { name } => self.checkpoint(app, window, name)?,
            Action::Resize { width, height } => window
                .set_size(u32::from(*width), u32::from(*height))
                .map_err(|error| error.to_string())?,
            Action::Focus => {
                if !window.raise() {
                    return Err("SDL window raise failed".into());
                }
            }
            Action::FocusLost => dispatch(
                app,
                window,
                &Event::Window {
                    timestamp: 0,
                    window_id: window.id(),
                    win_event: WindowEvent::FocusLost,
                },
            ),
            Action::WaitTest => {
                if !app.runtime_active() {
                    return Err(format!("Embedded test did not start: {}", app.status));
                }
            }
            Action::WaitIdle => {
                if let Some(error) = app.viewport.status() {
                    return Err(error.into());
                }
            }
            Action::Close => dispatch(app, window, &Event::Quit { timestamp: 0 }),
        }
        Ok(())
    }

    fn world_pointer(
        &self,
        app: &mut App,
        window: &Window,
        position: [f32; 3],
        pressed: Option<bool>,
    ) -> Result<(), String> {
        let point = app
            .viewport
            .project(glam::Vec3::from_array(position))
            .ok_or("World pointer is outside the viewport")?;
        let picked = app.viewport.pick(point);
        if pressed == Some(true) {
            exposed_scene(app, point)?;
        }
        let over_control = app
            .chrome
            .controls
            .iter()
            .rev()
            .find(|h| h.contains(point))
            .map(|h| h.id.key());
        if let Some(down) = pressed {
            mouse(app, window, MouseButton::Left, down, point)?;
        } else {
            move_pointer(app, window, point, [0.0, 0.0])?;
        }
        let record = serde_json::json!({"step":self.next,"world":position,"point":point,"picked":picked.map(|id|format!("{id:?}")),"over_control":over_control,"wall_drag":app.wall_drag.is_some(),"translation":app.translation.is_some(),"selected":app.selected.map(|id|format!("{id:?}")),"preparing":app.viewport.is_preparing(),"status":app.visible_status()});
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.script.output.join("pointer-events.jsonl"))
            .map_err(|e| e.to_string())?;
        writeln!(file, "{record}").map_err(|e| e.to_string())
    }
    fn checkpoint(&self, app: &App, window: &Window, name: &str) -> Result<(), String> {
        let safety = safety_snapshot(app);
        let mut value = serde_json::json!({
            "step": self.next, "document": app.document.as_ref().map(super::Document::raw),
            "dirty": app.has_unsaved_changes(),
            "selected": app.selected.map(|selected| format!("{selected:?}")),
            "status": app.visible_status(), "compile": app.compile.is_some(),
            "compile_feedback": app.compile.as_ref().map(|job| serde_json::json!({
                "scope":job.scope(), "cancelling":job.cancelling(), "progress":job.progress()
            })),
            "preparing": app.viewport.is_preparing(), "window": window.size(),
            "viewport_objects": app.viewport.object_count(),
            "environment_preview": app.viewport.environment_preview(),
            "lighting_quality": app.viewport.lighting_quality().name(),
            "navigation": app.navigation.checkpoint(),
            "visible_controls": app.chrome.controls.iter().map(|hit| hit.describe(app)).collect::<Vec<_>>(),
            "input_focus": window.has_input_focus(),
            "presentation_mode": app.viewport.presentation_mode(),
            "ui_focus": app.ui_focus.map(ui::ControlId::key),
            "audio_preview": app.preview_audio.stats(),
            "editor_resources":app.document.as_ref().map(super::Document::resource_snapshot),
            "process_heaps":crate::engine::resources::heap_diagnostics(),
            "preview_metrics":app.viewport.preview_metrics(),
            "preview_worker":app.viewport.worker_snapshot(),
            "axis_handles":app.viewport.axis_handles(),




            "thumbnail_cache_tiles":app.browser.cached_tiles(),
            "build_rows":app.build_status.rows.iter().map(|(id,result)|serde_json::json!({"id":id,"report":result.as_ref().ok(),"error":result.as_ref().err()})).collect::<Vec<_>>(),
            "drawable": window.size_in_pixels(), "camera_target": app.viewport.target(),
            "safety": safety,
        });
        for (key, entry) in [
            ("room_edge_handles", serde_json::json!(app.viewport.room_edge_handles())),
            ("simple_mode", serde_json::json!(app.view.simple)),
            ("behavior_draft", serde_json::json!(app.behavior.as_ref().map(|d| &d.plan))),
            ("globe_snow", globe_diagnostic(app)),
            ("audio_capture_frames", serde_json::json!(app.audio_capture.as_ref().map(crate::game::session::audio::Capture::frames))),
            ("audio_voices", serde_json::json!(app.preview_audio.voice_snapshot())),
            ("dock",serde_json::json!({"tab":format!("{:?}",app.dock.tab),"catalog":format!("{:?}",app.dock.catalog),"page":app.dock.page,"search":app.dock.search,"advanced":!app.view.simple})),
            ("context", context(app)),
            ("diagnostics", diagnostics(app)),
            ("scene_viewport",serde_json::json!(app.viewport.layout().viewport())),
            ("runtime_active", serde_json::json!(app.runtime_active())),
            ("runtime_preparing", serde_json::json!(app.runtime_preparing())),
            ("runtime_status", serde_json::json!(app.runtime_status())),
            ("operation_failure", serde_json::json!(app.operation_failure.as_ref().map(|failure| serde_json::json!({
                "operation": failure.kind.label(), "outcome": failure.issue.label(), "message": failure.message,
            })))),
            ("export_field", if let Some(super::Popup::ProjectText { field: super::projects::Field::Export, value: destination, error }) = &app.popup {
                serde_json::json!({ "value": destination, "error": error })
            } else {
                serde_json::Value::Null
            }),
            ("runtime", app.viewport.runtime_snapshot()),
            ("test_player_health", serde_json::json!(app.viewport.runtime_health().map(|(health, _)| health))),
            ("camera_eye",serde_json::json!(app.viewport.play_camera().ok().map(|pose|pose.eye.to_array()))),
            ("play_floor_pick",serde_json::json!(app.play_floor_pick.is_some())),
            ("can_undo",serde_json::json!(app.document.as_ref().is_some_and(super::Document::can_undo))),
            ("can_redo",serde_json::json!(app.document.as_ref().is_some_and(super::Document::can_redo))),
            (
                "lighting",
                serde_json::json!({"fixtures":app.lighting.fixtures,"switch":app.lighting.switch,"preview_off":app.lighting.preview_off}),
            ),
            (
                "placement_state",
                serde_json::json!(
                    app.placement
                        .as_ref()
                        .map(super::tools::construction::Placement::checkpoint)
                ),
            ),
            ("display_scale", serde_json::json!(window.display_scale())),
            ("pixel_density", serde_json::json!(window.pixel_density())),
            ("ui_scale", serde_json::json!(app.viewport.layout().scale)),
            (
                "wall_endpoint_handles",
                serde_json::json!(app.viewport.wall_endpoint_handles()),
            ),
            ("layers_hidden", serde_json::json!(app.focus.hidden)),
            (
                "isolated",
                serde_json::json!(app.focus.isolated.map(|id| format!("{id:?}"))),
            ),
            (
                "placement",
                serde_json::json!(app.placement.as_ref().map(|p| format!("{:?}", p.tool))),
            ),
        ] {
            drop(
                value
                    .as_object_mut()
                    .ok_or("Expected object")?
                    .insert(key.into(), entry),
            );
        }
        self.write_checkpoint(&value, name)
    }

    fn write_checkpoint(&self, value: &serde_json::Value, name: &str) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
        let path = self.script.output.join(format!("{name}.json"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| error.to_string())
    }
}

fn scripted_key(
    app: &mut App,
    window: &Window,
    key: &str,
    command: bool,
    shift: bool,
    pressed: Option<bool>,
    repeat: bool,
) -> Result<(), String> {
    let code = Keycode::from_name(key).ok_or("Unknown verification key")?;
    let mut modifiers = Mod::NOMOD;
    if command {
        modifiers |= Mod::LCTRLMOD;
    }
    if shift {
        modifiers |= Mod::LSHIFTMOD;
    }
    if pressed.is_none_or(|edge| edge) {
        key_event(app, window, code, modifiers, true, repeat);
    }
    if pressed.is_none_or(|edge| !edge) {
        key_event(app, window, code, modifiers, false, false);
    }
    Ok(())
}

const fn busy(app: &App) -> bool {
    app.compile.is_some()
        || app.needs_ui_tick()
        || app.viewport.is_preparing()
        || app.runtime_preparing()
        || app.build_status.busy()
        || app.safety_job.is_some()
        || app.navigation.is_baking()
}

fn validate(action: &Action) -> Result<(), String> {
    let valid = match action {
        Action::Control(request) => request.valid(),
        Action::ScrollScene { lines } | Action::ScrollView { lines } => {
            (1..=64).contains(&lines.unsigned_abs())
        }
        Action::Click { x, y } => valid_point(*x, *y),
        Action::Camera { eye, yaw, pitch } => {
            eye.iter()
                .all(|value| value.is_finite() && value.abs() <= 100_000.0)
                && yaw.is_finite()
                && pitch.is_finite()
                && pitch.abs() <= 90.0
        }
        Action::WorldClick { position }
        | Action::WorldPointer {
            position,
            pressed: _,
        } => position
            .iter()
            .all(|value| value.is_finite() && value.abs() <= 100_000.0),
        Action::Key {
            key,
            command: _,
            shift: _,
            pressed,
            repeat,
        } => {
            key.len() <= 32
                && Keycode::from_name(key).is_some()
                && (!repeat || *pressed == Some(true))
        }
        Action::Mouse {
            button,
            pressed: _,
            x,
            y,
        } => mouse_button(button).is_ok() && valid_point(*x, *y),
        Action::Motion { x, y, xrel, yrel } => {
            valid_point(*x, *y) && xrel.abs() <= 480.0 && yrel.abs() <= 272.0
        }
        Action::Text { text } => text.len() <= 256,
        Action::Capture { name } | Action::Checkpoint { name } => {
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        }
        Action::RespawnSpeech { modal: _ }
        | Action::WaitIdle
        | Action::WaitTest
        | Action::FocusLost
        | Action::Focus
        | Action::Close => true,
        Action::Resize { width, height } => {
            (960..=2560).contains(width) && (544..=1600).contains(height)
        }
    };
    valid
        .then_some(())
        .ok_or_else(|| "Invalid verification coordinates, key, text or evidence basename".into())
}

fn exposed_scene(app: &App, point: [f32; 2]) -> Result<(), String> {
    if !app.exposed_scene_at(point) {
        return Err("This world position is outside the active editor scene.".into());
    }
    if let Some(control) = app
        .chrome
        .controls
        .iter()
        .rev()
        .find(|hit| hit.contains(point))
    {
        return Err(format!(
            "World position is covered by {}.",
            control.id.key()
        ));
    }
    if let Some(height) = ui::feedback_height(app) {
        let layout = app.viewport.layout();
        if point[1] >= height.mul_add(-layout.scale, layout.bounds[3]) {
            return Err("The progress panel covers this world position.".into());
        }
    }
    Ok(())
}

/// A field path or catalog choice may be reused by several records. The
/// optional draft precondition identifies the owner separately from the row.
fn draft_context(app: &App) -> Option<serde_json::Value> {
    use super::Popup;
    let document = app.document.as_ref();
    if let Some(
        Popup::AuthoringForm(form)
        | Popup::TrimFinish {
            draft: form,
            page: _,
        },
    ) = &app.popup
    {
        let picker = matches!(app.popup, Some(Popup::TrimFinish { draft: _, page: _ }));
        let mut key = form.control_target(app)?;
        let path = if picker {
            let path = form.picker_path()?;
            key.push_str(path);
            Some(path)
        } else {
            None
        };
        return Some(serde_json::json!({
            "kind":"authoring", "key":key, "picker":path,
            "target": form.target_handle().map(super::document::ObjectHandle::serial),
            "revision": form.base_revision().sequence(),
        }));
    }
    if let Some(
        Popup::Components { page }
        | Popup::ComponentText {
            page,
            field: _,
            value: _,
            error: _,
        },
    ) = &app.popup
    {
        let template = app.selected.and_then(|id| {
            let super::document::ObjectId::SpawnPoint(index) = id else {
                return None;
            };
            Some(document?.level().spawn_points.get(index)?.template.as_str())
        });
        let selection = app.selected.and_then(|id| ui::object_target(app, id));
        return Some(serde_json::json!({
            "kind":"components","target":page.target(),"owner":selection,"template":template,
            "key":format!("components:{}/{}",page.target(),selection.as_deref().unwrap_or("map")),
            "revision":document.map(|doc|doc.revision().sequence()),
            "picker":app.component_selection.picker.as_ref().map(|picker|picker.field.key),
        }));
    }
    let mut detail = if let Some(Popup::Physical(properties)) = &app.popup {
        properties.context()
    } else if let Some(Popup::Spawns(draft)) = &app.popup {
        serde_json::json!({"kind":"spawns","target":draft.target(super::tools::spawns::Command::Apply)})
    } else if let Some(Popup::PropHunt(_)) = &app.popup {
        let target = super::tools::prop_hunt::Command::ApplyStart.target(app)?;
        serde_json::json!({"kind":"prop-hunt","target":target})
    } else {
        ui::script_context(app)?
    };
    if let Some(fields) = detail.as_object_mut()
        && let (Some(kind), Some(target)) = (
            fields.get("kind").and_then(serde_json::Value::as_str),
            fields.get("target").and_then(serde_json::Value::as_str),
        )
    {
        let mut key = format!("{kind}:{target}");
        if let Some(owner) = fields.get("owner").and_then(serde_json::Value::as_str) {
            key.push('/');
            key.push_str(owner);
        }
        let _prior = fields.insert("key".into(), serde_json::Value::String(key));
    }
    Some(detail)
}

fn scene_tool(app: &App) -> (&'static str, Option<String>) {
    use super::{
        playtest::play_here::FloorTarget, tools::elevators, tools::escalators, tools::lighting,
    };
    use ui::Action as A;
    if let Some(super::Popup::PropHunt(panel)) = &app.popup
        && panel.input.is_none()
        && panel.start.as_ref().is_some_and(|start| start.picking)
    {
        let pick = super::tools::prop_hunt::Command::PickFloor;
        return (A::PropHunt(pick).command(), pick.target(app));
    }
    if let Some(placement) = &app.placement {
        return (A::Place(placement.tool).command(), None);
    }
    if let Some(mode) = app.elevators.mode {
        return match mode {
            elevators::Mode::Place => (A::Elevator(elevators::Command::Place).command(), None),
            elevators::Mode::Link(i) => (
                A::Elevator(elevators::Command::Link).command(),
                app.elevator_target(i),
            ),
        };
    }
    if let Some(draft) = app.escalator {
        let command = match draft {
            escalators::Draft::Connect(_) => escalators::Command::Connect,
            escalators::Draft::Free {
                dimensions: _,
                turn: _,
                hover: _,
            } => escalators::Command::Free,
        };
        return (A::Escalator(command).command(), None);
    }
    if app.lighting.preview_off || app.lighting.painting {
        let tool = if app.lighting.preview_off {
            lighting::Command::Preview
        } else {
            lighting::Command::Paint
        };
        let switch = app
            .lighting
            .switch
            .and_then(|i| ui::object_target(app, super::document::ObjectId::Prop(i)));
        return (A::Lighting(tool).command(), switch);
    }
    if app.navigation.visible
        && let Some(goal) = app.navigation.pick_goal
    {
        return (A::NavPick(goal).command(), None);
    }
    let tool = match &app.play_floor_pick {
        Some(FloorTarget::Test) => A::PlayFloor.command(),
        Some(FloorTarget::Start) => A::PlayerPick.command(),
        None if app.viewport.selected_rooms.is_some() => "room.select",
        None => "scene.select",
    };
    (tool, None)
}

fn context(app: &App) -> serde_json::Value {
    let document = app.document.as_ref();
    let selection = app.selected.and_then(|id| ui::object_target(app, id));
    let (tool, tool_target) = scene_tool(app);
    serde_json::json!({
        "project": document.map(super::Document::root),
        "member": document.map(super::Document::level_id),
        "revision": document.map(|doc| doc.revision().sequence()),
        "selection": selection,
        "draft": draft_context(app),
        "input": input_context(app),
        "label": app.selected_label(),
        "locked": app.selected.is_some_and(|id| !app.editable(id)),
        "rooms": app.viewport.selected_rooms,
        "mode": if app.view.simple { "basic" } else { "advanced" },
        "lighting": if app.viewport.environment_preview() {"authored"} else {"neutral"},
        "tool": tool,
        "tool_target": tool_target,
        "grid": app.view.grid, "snap": app.view.snap, "step_m": app.step,
        "query": app.catalog_filter().query,
        "chosen_asset": app.chosen_asset(),
        "focused": app.ui_focus.map(ui::ControlId::key),
        "focused_target": app.chrome.controls.iter().find(|hit|Some(hit.id) == app.ui_focus).and_then(|hit|hit.target(app)),
    })
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "Free text and numeric sheets have an input owner outside their action buttons."
)]
fn input_context(app: &App) -> Option<serde_json::Value> {
    use super::Popup;
    let (role, label, value) = match app.popup.as_ref()? {
        Popup::Number {
            field,
            value,
            touched: _,
            error: _,
        } => ("number", app.field_label(*field), value),
        Popup::ComponentText {
            field,
            value,
            page: _,
            error: _,
        } => ("text", field.label, value),
        Popup::ProjectText {
            field: _,
            value,
            error: _,
        } => ("text", "Project value", value),
        _ => return None,
    };
    Some(serde_json::json!({"role": role, "label": label, "value": value, "unit": ui::unit(label)}))
}

fn draft_diagnostic(app: &App) -> Option<serde_json::Value> {
    let (source, message, field) = app.popup.as_ref()?.draft_issue()?;
    let control =
        field.and_then(|action| app.chrome.controls.iter().find(|hit| hit.action == action));
    Some(serde_json::json!({
        "source":source, "severity":"error","message":message,
        "control":control.map(|hit| hit.action.command()), "target":control.and_then(|hit| hit.target(app)),
        "field":control.and_then(|hit| hit.describe(app).get("label").cloned()),
    }))
}

fn diagnostics(app: &App) -> serde_json::Value {
    use super::Popup;
    let mut entries = Vec::new();
    if let Some(issue) = draft_diagnostic(app) {
        entries.push(issue);
    }
    if let Some(script) = script_diagnostic(app) {
        entries.push(script);
    }
    if matches!(app.popup, Some(Popup::Components { page: _ }))
        && let Some(picker) = &app.component_selection.picker
        && let Some(message) = &picker.error
    {
        entries.push(serde_json::json!({
            "source":"component","severity":"error","message":message,"field":picker.field.key,
            "control":ui::Action::ComponentApply.command(),
        }));
    }
    if let Some(error) = &app.operation_failure {
        entries.push(serde_json::json!({
            "source": error.kind.label(), "severity": "error", "message": error.message,
            "outcome": error.issue.label(), "control": ui::Action::OperationDetails.command(),
        }));
    }
    if let Some(job) = &app.compile {
        let message = job.diagnostics();
        if !message.is_empty() {
            entries.push(serde_json::json!({
                "source": "compiler", "message": message, "progress": job.progress(),
                "control": ui::Action::BuildDetails.command()
            }));
        }
    }
    if let Some(Popup::Number {
        field,
        value: _,
        touched: _,
        error: Some(message),
    }) = &app.popup
    {
        entries.push(serde_json::json!({
            "source": "field", "message": message,
            "field": app.field_label(*field), "control": ui::Action::Field(*field).command(),
        }));
    }
    if let Some(Popup::ComponentText {
        field,
        error: Some(message),
        page: _,
        value: _,
    }) = &app.popup
    {
        entries.push(serde_json::json!({
            "source": "component", "message": message, "field": field.key,
            "control": ui::Action::ComponentApply.command(),
        }));
    }
    serde_json::Value::Array(entries)
}

fn script_diagnostic(app: &App) -> Option<serde_json::Value> {
    use super::Popup;
    if app.script_feedback.is_empty()
        || !matches!(
            app.popup,
            Some(
                Popup::Scripts
                    | Popup::ScriptDiagnostics
                    | Popup::ScriptEdit {
                        path: _,
                        cursor: _,
                        scroll: _,
                        all: _
                    }
                    | Popup::ScriptHandlers {
                        target: _,
                        path: _,
                        names: _,
                        page: _
                    }
                    | Popup::ScriptScope(_)
            )
        )
    {
        return None;
    }
    let problem = app.script_problem();
    let control = app
        .chrome
        .controls
        .iter()
        .find(|hit| {
            matches!(
                hit.action,
                ui::Action::ScriptOpen(_)
                    | ui::Action::ScriptScope(super::tools::scripting::Command::Edit)
            ) && hit.target(app).as_deref() == problem.map(|(path, _)| path)
        })
        .or_else(|| {
            app.chrome.controls.iter().find(|hit| {
                matches!(
                    hit.action,
                    ui::Action::ScriptDiagnostics | ui::Action::Scripts
                )
            })
        });
    Some(serde_json::json!({
        "source":"luau", "severity":if app.script_error() {"error"} else {"info"},
        "message":app.script_feedback, "path":problem.map(|(path,_)|path),
        "line":problem.and_then(|(_,line)|line),"control":control.map(|hit|hit.action.command()),
        "target":control.and_then(|hit|hit.target(app)),
    }))
}

fn globe_diagnostic(app: &App) -> serde_json::Value {
    let (count, vertex) = app.viewport.globe_sample();
    serde_json::json!({"particles":count,"first_vertex":vertex})
}

fn valid_point(x: f32, y: f32) -> bool {
    (0.0..480.0).contains(&x) && (0.0..272.0).contains(&y)
}

fn scroll_scene(app: &mut App, window: &Window, lines: i16, viewport: bool) -> Result<(), String> {
    let [x, y] = window_point(
        window,
        if viewport {
            [300.0, 140.0]
        } else if matches!(app.popup, Some(super::Popup::SceneSearch(_))) {
            app.viewport.layout().point([150.0, 90.0], true)
        } else {
            [50.0, 90.0]
        },
    )?;
    let direction = f32::from(lines.signum());
    for _ in 0..lines.unsigned_abs() {
        dispatch(
            app,
            window,
            &Event::MouseWheel {
                timestamp: 0,
                window_id: window.id(),
                which: 0,
                x: 0.0,
                y: direction,
                direction: sdl3::mouse::MouseWheelDirection::Normal,
                mouse_x: x,
                mouse_y: y,
                integer_x: 0_i32,
                integer_y: i32::from(lines.signum()),
            },
        );
    }
    Ok(())
}

fn dispatch(app: &mut App, window: &Window, event: &Event) {
    app.dispatch_event(event, window);
}

fn click(app: &mut App, window: &Window, point: [f32; 2]) -> Result<(), String> {
    mouse(app, window, MouseButton::Left, true, point)?;
    mouse(app, window, MouseButton::Left, false, point)
}

fn mouse_button(name: &str) -> Result<MouseButton, String> {
    match name {
        "left" => Ok(MouseButton::Left),
        "middle" => Ok(MouseButton::Middle),
        "right" => Ok(MouseButton::Right),
        _ => Err("Unknown verification mouse button".into()),
    }
}

fn mouse(
    app: &mut App,
    window: &Window,
    button: MouseButton,
    pressed: bool,
    point: [f32; 2],
) -> Result<(), String> {
    let [x, y] = window_point(window, point)?;
    let event = if pressed {
        Event::MouseButtonDown {
            timestamp: 0,
            window_id: window.id(),
            which: 0,
            mouse_btn: button,
            clicks: 1,
            x,
            y,
        }
    } else {
        Event::MouseButtonUp {
            timestamp: 0,
            window_id: window.id(),
            which: 0,
            mouse_btn: button,
            clicks: 1,
            x,
            y,
        }
    };
    dispatch(app, window, &event);
    Ok(())
}

fn move_pointer(
    app: &mut App,
    window: &Window,
    [x, y]: [f32; 2],
    [xrel, yrel]: [f32; 2],
) -> Result<(), String> {
    let [logical_x, logical_y] = window_point(window, [x, y])?;
    let [origin_x, origin_y] = window_point(window, [0.0, 0.0])?;
    let [relative_x, relative_y] = window_point(window, [xrel, yrel])?;
    dispatch(
        app,
        window,
        &Event::MouseMotion {
            timestamp: 0,
            window_id: window.id(),
            which: 0,
            mousestate: MouseState::from_sdl_state(0),
            x: logical_x,
            y: logical_y,
            xrel: relative_x - origin_x,
            yrel: relative_y - origin_y,
        },
    );
    Ok(())
}

fn key_event(
    app: &mut App,
    window: &Window,
    code: Keycode,
    modifiers: Mod,
    pressed: bool,
    repeat: bool,
) {
    let event = if pressed {
        Event::KeyDown {
            timestamp: 0,
            window_id: window.id(),
            keycode: Some(code),
            scancode: None,
            keymod: modifiers,
            repeat,
            which: 0,
            raw: 0,
        }
    } else {
        Event::KeyUp {
            timestamp: 0,
            window_id: window.id(),
            keycode: Some(code),
            scancode: None,
            keymod: modifiers,
            repeat: false,
            which: 0,
            raw: 0,
        }
    };
    dispatch(app, window, &event);
}

fn safety_snapshot(app: &App) -> Option<serde_json::Value> {
    let report = app.safety_report.as_ref()?;
    let findings = report
        .findings
        .iter()
        .map(|finding| {
            serde_json::json!({
                "check":finding.check,"title":finding.title,"category":finding.category.label(),
                "severity":finding.severity.label(),"risk":finding.risk,"position":finding.position,"bounds":{"min":finding.bounds.min,"max":finding.bounds.max},
                "objects":finding.objects.iter().map(|object|format!("{object:?}")).collect::<Vec<_>>(),
                "placement_ignore":finding.placement_ignore.as_ref().map(|state|serde_json::json!({"key":state.key,"active":state.active})),
                "surface_count":finding.surfaces.len(),"fix":finding.fix.as_ref().map(|fix|&fix.title)
            })
        })
        .collect::<Vec<_>>();
    Some(serde_json::json!({
        "total_findings":report.total_findings,
        "omitted_findings":report.omitted_findings,
        "findings":findings,
    }))
}

fn window_point(window: &Window, [x, y]: [f32; 2]) -> Result<[f32; 2], String> {
    let (width, height) = window.size_in_pixels();
    let (logical_width, logical_height) = window.size();
    if width == 0 || height == 0 || logical_width == 0 || logical_height == 0 {
        return Err("Cannot verify clicks on an empty window".into());
    }
    let viewport = DrawableSize::new(width, height).ui_viewport();
    let float = |value: u32| -> Result<f32, String> {
        u16::try_from(value)
            .map(f32::from)
            .map_err(|error| error.to_string())
    };
    let origin_x = float(u32::try_from(viewport.x).map_err(|error| error.to_string())?)?;
    let origin_y = float(u32::try_from(viewport.y).map_err(|error| error.to_string())?)?;
    let fitted_width = float(u32::try_from(viewport.width).map_err(|error| error.to_string())?)?;
    let fitted_height = float(u32::try_from(viewport.height).map_err(|error| error.to_string())?)?;
    Ok([
        (origin_x + x * fitted_width / 480.0) * float(logical_width)? / float(width)?,
        (origin_y + y * fitted_height / 272.0) * float(logical_height)? / float(height)?,
    ])
}
