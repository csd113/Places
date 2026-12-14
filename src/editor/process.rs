//! Nonblocking compiler and player ownership. No subprocess changes cwd or
//! resolves resources independently of the shared installation/path policy.

mod child;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use crate::engine::paths;
use crate::engine::project::ProjectFolder;
use crate::map_compiler::events::{Outcome, Progress};
use crate::map_compiler::{BuildReport, project};

use super::bakes::Preferences;
use child::{CapturedChild, StopPolicy};

#[derive(Clone, Debug)]
pub struct ToolPaths {
    pub compiler: PathBuf,
    pub game: PathBuf,
}

impl ToolPaths {
    /// Resolves sibling tools or explicit environment overrides once, without
    /// searching cwd or PATH. CLI overrides can replace either public path.
    ///
    /// # Errors
    /// Reports unavailable executable/launch paths or empty overrides.
    pub fn discover() -> Result<Self, String> {
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let parent = executable
            .parent()
            .ok_or("Editor executable has no parent directory")?;
        let sibling = |name: &str| {
            parent.join(if cfg!(windows) {
                format!("{name}.exe")
            } else {
                name.into()
            })
        };
        Ok(Self {
            compiler: tool_override("PLACES_COMPILER", sibling("places-map-compiler"))?,
            game: tool_override("PLACES_GAME", sibling("places"))?,
        })
    }

    /// # Errors
    /// Rejects empty paths or unavailable launch directories.
    pub fn set_compiler(&mut self, path: &Path) -> Result<(), String> {
        self.compiler = absolute(path)?;
        Ok(())
    }

    /// # Errors
    /// Rejects empty paths or unavailable launch directories.
    pub fn set_game(&mut self, path: &Path) -> Result<(), String> {
        self.game = absolute(path)?;
        Ok(())
    }
}

fn tool_override(name: &str, fallback: PathBuf) -> Result<PathBuf, String> {
    std::env::var_os(name).map_or(Ok(fallback), |value| absolute(Path::new(&value)))
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("An executable path must not be empty".into());
    }
    if path.is_absolute() {
        Ok(path.into())
    } else {
        Ok(std::env::current_dir()
            .map_err(|error| error.to_string())?
            .join(path))
    }
}

fn tool_command(path: &Path) -> Result<Command, String> {
    if !path.is_absolute() || !path.is_file() {
        return Err(format!(
            "Executable is missing or not an absolute file: {}",
            path.display()
        ));
    }
    let mut command = Command::new(path);
    let _assets = command.env(paths::ASSET_ROOT_ENV, paths::assets()?);
    let user = paths::user()?;
    let _state = command.env(paths::STATE_ROOT_ENV, &user.data);
    let _config = command.env(paths::CONFIG_ROOT_ENV, &user.config);
    let _cache = command.env(paths::CACHE_ROOT_ENV, &user.cache);
    Ok(command)
}

#[derive(Debug)]
pub enum BuildOutcome {
    Succeeded(Box<BuildReport>),
    Failed(String),
    Cancelled,
    Unconfirmed { error: String, cancelling: bool },
}

pub struct CompileJob {
    process: CapturedChild,
    output: PathBuf,
    progress: Option<Progress>,
    activity: Option<(
        std::time::Instant,
        std::sync::Arc<crate::map_compiler::activity::Activity>,
    )>,
    diagnostics: String,
    finished: bool,
    retain_receipt: bool,
    lighting_selection: Option<String>,
    scope: String,
    started: std::time::Instant,
}

impl CompileJob {
    /// Starts complete-project export or source recovery through the same compiler protocol.
    /// # Errors
    /// Returns launch/configuration errors.
    pub fn operation(
        tools: &ToolPaths,
        operation: &str,
        source: &Path,
        output: &Path,
    ) -> Result<Self, String> {
        Self::project_operation(tools, operation, source, output, None, None)
    }

    pub(super) fn export_project(
        tools: &ToolPaths,
        source: &Path,
        output: &Path,
        expected_index: Option<&str>,
        preferences: Preferences,
    ) -> Result<Self, String> {
        Self::project_operation(
            tools,
            "export-project",
            source,
            output,
            expected_index,
            Some(preferences),
        )
    }

    fn project_operation(
        tools: &ToolPaths,
        operation: &str,
        source: &Path,
        output: &Path,
        expected_index: Option<&str>,
        preferences: Option<Preferences>,
    ) -> Result<Self, String> {
        let mut command = tool_command(&tools.compiler)?;
        let _configured = command
            .arg(operation)
            .arg(source)
            .arg("--out")
            .arg(output)
            .arg("--asset-root")
            .arg(paths::assets()?)
            .arg("--events")
            .arg("--progress")
            .arg("off");
        if operation == "export-project" {
            let _variants = command
                .env(crate::map_compiler::activity::ENV, "1")
                .arg("--variants")
                .arg("static,full");
            if let Some(selected) = preferences {
                selected.configure(&mut command);
            }
        }
        if let Some(expected) = expected_index {
            let _check = command.arg("--expect-project-index").arg(expected);
        }
        Ok(Self {
            process: CapturedChild::spawn(&mut command, StopPolicy::Cooperative, true)?,
            output: output.into(),
            activity: None,
            progress: None,
            diagnostics: String::new(),
            finished: false,
            retain_receipt: operation == "export-project",
            lighting_selection: preferences.map(Preferences::selection),
            scope: match operation {
                "export-project" if expected_index.is_some() => {
                    "Update opened .placesmap / each level in turn"
                }
                "export-project" => "Complete project export / each level in turn",
                "import-project" | "open-project-package" => "Complete project source recovery",
                "check-project" => "Complete project validation",
                _ => "Compiler operation",
            }
            .into(),
            started: std::time::Instant::now(),
        })
    }
    /// Starts one build from already saved project documents. The caller owns
    /// the single job slot and must save/resolve dirty state before calling.
    ///
    /// # Errors
    /// Rejects undeclared levels, escaped/default output paths and launch errors.
    pub fn start(tools: &ToolPaths, folder: &ProjectFolder, level: &str) -> Result<Self, String> {
        Self::start_with_preferences(tools, folder, level, None)
    }

    pub(super) fn start_with_preferences(
        tools: &ToolPaths,
        folder: &ProjectFolder,
        level: &str,
        preferences: Option<Preferences>,
    ) -> Result<Self, String> {
        let output = project::output_path(folder.root(), Some(level))?;
        let parent = output
            .parent()
            .ok_or("Build output has no parent directory")?;
        let canonical_parent = std::fs::canonicalize(parent).map_err(|error| error.to_string())?;
        if !canonical_parent.starts_with(folder.root()) {
            return Err("Build output must remain inside the chosen project".into());
        }
        if let Ok(metadata) = std::fs::symlink_metadata(&output)
            && (!metadata.is_file() || metadata.file_type().is_symlink())
        {
            return Err(format!(
                "Build output must be a regular package file: {}",
                output.display()
            ));
        }
        let mut command = tool_command(&tools.compiler)?;
        let _configured = command
            .env(crate::map_compiler::activity::ENV, "1")
            .arg("build")
            .arg(folder.root())
            .arg("--level")
            .arg(level)
            .arg("--out")
            .arg(&output)
            .arg("--asset-root")
            .arg(paths::assets()?)
            .arg("--events")
            .arg("--progress")
            .arg("off")
            .arg("--variants")
            .arg("static,full");
        if let Some(selected) = preferences {
            selected.configure(&mut command);
        }
        Ok(Self {
            process: CapturedChild::spawn(&mut command, StopPolicy::Cooperative, true)?,
            output,
            activity: None,
            progress: None,
            diagnostics: String::new(),
            finished: false,
            retain_receipt: true,
            lighting_selection: preferences.map(Preferences::selection),
            scope: format!("Current level: {level} / other level outputs kept"),
            started: std::time::Instant::now(),
        })
    }

    #[must_use]
    pub(super) fn locations(&self) -> Option<Box<crate::map_compiler::events::Locations>> {
        self.process.capture().locations
    }

    #[must_use]
    pub fn scope(&self) -> &str {
        &self.scope
    }

    #[must_use]
    pub fn elapsed(&self) -> std::time::Duration {
        self.started.elapsed()
    }

    #[must_use]
    pub fn output(&self) -> &Path {
        &self.output
    }

    #[must_use]
    pub(super) fn activity(&self) -> Option<&crate::map_compiler::activity::Activity> {
        let (received, activity) = self.activity.as_ref()?;
        (!self.cancelling()
            && !self.finished
            && received.elapsed() < std::time::Duration::from_millis(500)
            && activity.matches(self.progress()?))
        .then_some(activity)
    }

    #[must_use]
    pub const fn progress(&self) -> Option<&Progress> {
        self.progress.as_ref()
    }

    #[must_use]
    pub fn diagnostics(&self) -> &str {
        &self.diagnostics
    }

    #[must_use]
    pub const fn cancelling(&self) -> bool {
        self.process.stopping()
    }

    pub fn cancel(&mut self) {
        self.process.stop();
    }

    /// Drains bounded feedback and checks process completion without waiting.
    pub fn poll(&mut self) -> Option<BuildOutcome> {
        if self.finished {
            return None;
        }
        let polled = self.process.poll();
        let capture = self.process.capture();
        self.progress.clone_from(&capture.progress);
        self.activity = if capture.terminal.is_none() && capture.protocol_error.is_none() {
            capture.activity.clone()
        } else {
            None
        };
        self.diagnostics.clone_from(&capture.diagnostics);
        let cancelling = self.cancelling();
        let mut result = match polled {
            Ok(None) => return None,
            Ok(Some(status)) => {
                completed_build(status.success(), &self.output, &capture, cancelling)
            }
            Err(error) => BuildOutcome::Unconfirmed { error, cancelling },
        };
        if let Some(progress) = &self.progress
            && let BuildOutcome::Failed(error)
            | BuildOutcome::Unconfirmed {
                error,
                cancelling: _,
            } = &mut result
        {
            error.insert_str(
                0,
                &format!(
                    "Last progress on {} / {} {}\n",
                    progress.source, progress.variant, progress.stage
                ),
            );
        }
        self.finished = true;
        if self.retain_receipt
            && let Err(error) = self.write_receipt(&result)
        {
            crate::engine::logging::warn(format_args!("[editor-build-receipt] {error}"));
        }
        Some(result)
    }

    fn write_receipt(&self, result: &BuildOutcome) -> Result<(), String> {
        use super::document::persistence::{atomic_create, atomic_replace};
        let (file, status, report, message) = match result {
            BuildOutcome::Succeeded(report) => ("success", "success", Some(report), None),
            BuildOutcome::Failed(error) => ("failure", "failed", None, Some(error)),
            BuildOutcome::Unconfirmed {
                error,
                cancelling: _,
            } => ("failure", "unconfirmed", None, Some(error)),
            BuildOutcome::Cancelled => return Ok(()),
        };
        let path = paths::user()?
            .diagnostics()
            .join(format!("editor-build-{file}.json"));
        let bytes = serde_json::to_vec_pretty(&serde_json::json!({
            "version": 1_u32,
            "status": status,
            "output": self.output,
            "scope": self.scope,
            "lighting_selection": self.lighting_selection,
            "last_progress": self.progress,
            "report": report,
            "message": message,
        }))
        .map_err(|error| error.to_string())?;
        match std::fs::symlink_metadata(&path) {
            Ok(entry) if entry.is_file() => atomic_replace(&path, &bytes),
            Ok(_) => Err(format!("Not a regular receipt file: {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                atomic_create(&path, &bytes)
            }
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }
}

fn completed_build(
    success: bool,
    output: &Path,
    capture: &child::Capture,
    cancelling: bool,
) -> BuildOutcome {
    if let Some(error) = &capture.protocol_error {
        return BuildOutcome::Unconfirmed {
            error: format!("Compiler event error: {error}"),
            cancelling,
        };
    }
    match capture.terminal.as_ref() {
        Some((Outcome::Success, Some(report), _))
            if success && capture.started && Path::new(&report.out) == output =>
        {
            BuildOutcome::Succeeded(report.clone())
        }
        Some((Outcome::Cancelled, None, _)) if !success => BuildOutcome::Cancelled,
        Some((Outcome::Failed, None, message)) if !success => BuildOutcome::Failed(
            message
                .clone()
                .unwrap_or_else(|| "Compiler reported failure".into()),
        ),
        Some(_) => BuildOutcome::Unconfirmed {
            error: "Compiler result and exit status do not agree".into(),
            cancelling,
        },
        None => BuildOutcome::Unconfirmed {
            error: if capture.diagnostics.is_empty() {
                "Compiler exited without a final result event".into()
            } else {
                format!(
                    "Compiler exited without a final result: {}",
                    capture.diagnostics
                )
            },
            cancelling,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayPhase {
    Importing,
    Playing,
}

#[derive(Debug)]
pub enum PlayOutcome {
    Returned,
    Stopped,
    Failed(String),
}

pub struct PlayJob {
    trace_directory: PathBuf,
    process: CapturedChild,
    tools: ToolPaths,
    level: String,
    pose: Option<crate::game::play_spawn::Pose>,
    state_root: PathBuf,
    phase: PlayPhase,
    stopping: bool,
    finished: bool,
    diagnostics: String,
}

impl PlayJob {
    /// Imports through the player's stable import boundary, then launches the
    /// direct player with the exact selected ID. Both steps remain asynchronous.
    ///
    /// # Errors
    /// Reports missing packages/tools or process creation errors.
    pub fn start(tools: &ToolPaths, package: &Path, level: &str) -> Result<Self, String> {
        Self::start_at(tools, package, level, None)
    }

    pub(crate) fn start_at(
        tools: &ToolPaths,
        package: &Path,
        level: &str,
        pose: Option<crate::game::play_spawn::Pose>,
    ) -> Result<Self, String> {
        let canonical_package = std::fs::canonicalize(package)
            .map_err(|error| format!("Package {}: {error}", package.display()))?;
        let normal_root = play_state_root(&paths::user()?.cache, &canonical_package, level);
        let state_root = if pose.is_some() {
            normal_root.join("play-here")
        } else {
            normal_root
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let trace_directory = state_root.join(format!("behavior-trace-{stamp}"));
        let mut command = tool_command(&tools.game)?;
        let _configured = command.arg("--import").arg(canonical_package);
        configure_play(&mut command, &state_root);
        Ok(Self {
            process: CapturedChild::spawn(&mut command, StopPolicy::Terminate, false)?,
            tools: tools.clone(),
            trace_directory,
            level: level.into(),
            pose,
            state_root,
            phase: PlayPhase::Importing,
            stopping: false,
            finished: false,
            diagnostics: String::new(),
        })
    }

    #[must_use]
    pub const fn phase(&self) -> PlayPhase {
        self.phase
    }

    #[must_use]
    pub fn diagnostics(&self) -> &str {
        &self.diagnostics
    }

    #[must_use]
    pub fn runtime_trace_path(&self) -> PathBuf {
        self.trace_directory.join("ai-state.txt")
    }

    pub fn stop(&mut self) {
        self.stopping = true;
        self.process.stop();
    }

    pub fn poll(&mut self) -> Option<PlayOutcome> {
        if self.finished {
            return None;
        }
        let polled = self.process.poll();
        self.diagnostics
            .clone_from(&self.process.capture().diagnostics);
        let result = match polled {
            Ok(None) => return None,
            Ok(Some(_)) if self.stopping => PlayOutcome::Stopped,
            Ok(Some(status)) if !status.success() => PlayOutcome::Failed(self.failure(status)),
            Ok(Some(_)) if self.phase == PlayPhase::Importing => match self.launch_player() {
                Ok(()) => return None,
                Err(error) => PlayOutcome::Failed(error),
            },
            Ok(Some(_)) => PlayOutcome::Returned,
            Err(error) => PlayOutcome::Failed(error),
        };
        self.finished = true;
        Some(result)
    }

    fn failure(&self, status: ExitStatus) -> String {
        format!(
            "Player {:?} failed ({status}): {}",
            self.phase, self.diagnostics
        )
    }

    fn launch_player(&mut self) -> Result<(), String> {
        let mut command = tool_command(&self.tools.game)?;
        let _configured = command.env("PLACES_LEVEL", &self.level);
        configure_play(&mut command, &self.state_root);
        if let Some(pose) = self.pose.take() {
            let _pose = command.env("PLACES_PLAY_HERE", pose.encode());
        }
        let _trace = command.env("PLACES_NAV_DEBUG", &self.trace_directory);
        self.process = CapturedChild::spawn(&mut command, StopPolicy::Terminate, false)?;
        self.phase = PlayPhase::Playing;
        Ok(())
    }
}

fn play_state_root(cache: &Path, package: &Path, level: &str) -> PathBuf {
    // Canonical package identity separates projects that use the same source
    // filename, even when their level IDs also match. Encoded OS bytes preserve
    // non-UTF8 native paths; only the resulting portable hash enters the path.
    let mut identity = package.as_os_str().as_encoded_bytes().to_vec();
    identity.push(0);
    identity.extend_from_slice(level.as_bytes());
    cache
        .join("editor-play")
        .join(crate::engine::package::hash::sha256_hex(&identity))
}

fn configure_play(command: &mut Command, state_root: &Path) {
    // Editor test runs must never install packages or settings into the user's
    // normal player profile. Import and windowed play share this isolated root.
    let _overrides = command
        .env_remove("PLACES_SPAWN")
        .env_remove("PLACES_PLAY_HERE");
    let _state = command.env(paths::STATE_ROOT_ENV, state_root);
    let _config = command.env(paths::CONFIG_ROOT_ENV, state_root.join("config"));
    let _cache = command.env(paths::CACHE_ROOT_ENV, state_root.join("cache"));
}

#[cfg(test)]
#[path = "tests/process.rs"]
mod tests;

// Verification has no cooperative cancellation protocol. Own and reap its child
// just like Build/Play, with bounded output, a 60s deadline and immediate kill on
// cancel/shutdown. No detached verifier can hold Planner::drop indefinitely.
pub(super) fn verify_output(
    command: &mut Command,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Vec<u8>, String> {
    verify_output_with_timeout(command, cancel, std::time::Duration::from_secs(60))
}

fn verify_output_with_timeout(
    command: &mut Command,
    cancel: &std::sync::atomic::AtomicBool,
    timeout: std::time::Duration,
) -> Result<Vec<u8>, String> {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    let mut process = CapturedChild::spawn_json(command)?;
    let started = Instant::now();
    let mut stopped = None;
    let mut failure = None;
    loop {
        if let Some(status) = process.poll()? {
            let capture = process.capture();
            if let Some(error) = failure.or(capture.protocol_error) {
                return Err(error);
            }
            return if status.success() {
                Ok(capture.output)
            } else {
                Err(capture.diagnostics.chars().take(300).collect())
            };
        }
        if stopped.is_none() {
            let stop_reason = if cancel.load(Ordering::Relaxed) {
                Some("Bake status check cancelled".into())
            } else if started.elapsed() >= timeout {
                Some("Bake status verifier exceeded 60 second deadline".into())
            } else {
                process.capture().protocol_error
            };
            if let Some(error) = stop_reason {
                failure = Some(error);
                process.stop();
                stopped = Some(Instant::now());
            }
        }
        // A child can exit while a broken descendant retains its output pipe.
        // The child itself is reaped by poll/drop; pipe completion cannot hold
        // editor shutdown beyond the existing tool ownership grace.
        if stopped.is_some_and(|when| when.elapsed() >= Duration::from_secs(8)) {
            return Err(failure.unwrap_or_else(|| "Verifier output did not close".into()));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
#[path = "tests/verifier.rs"]
mod verifier_tests;
