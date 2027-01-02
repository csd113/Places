//! The editor owns one cancellable publication and one isolated player.
//! Only the player needs a child process.

mod child;
#[cfg(unix)]
mod containment_unix;
#[cfg(not(any(unix, windows)))]
mod containment_unsupported;
#[cfg(windows)]
mod containment_windows;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use crate::engine::paths;
use crate::engine::project::ProjectFolder;
use crate::map_compiler::events::Progress;
use crate::map_compiler::{BuildReport, BuildRequest, job, project};

use child::CapturedChild;

#[derive(Clone, Debug)]
pub struct ToolPaths {
    pub game: PathBuf,
}

impl ToolPaths {
    /// Finds the game once without searching the working directory or PATH.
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
            game: tool_override("PLACES_GAME", sibling("places"))?,
        })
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
    Cancelled { retained: bool },
    Unconfirmed { error: String, cancelling: bool },
}

/// Stable material for a play profile. Checking the file again at both
/// ends of import also prevents starting another revision by accident.
#[derive(Clone, Debug)]
pub(super) struct PlayPublication {
    package: PathBuf,
    content: String,
    stamp: crate::engine::package::world::PackageFileIdentity,
}

impl PlayPublication {
    fn capture(path: &Path) -> Result<Self, String> {
        let package = std::fs::canonicalize(path).map_err(|error| error.to_string())?;
        let (descriptor, stamp) = crate::engine::package::release::publication(&package)?;
        Ok(Self {
            package,
            content: descriptor.content_hash,
            stamp,
        })
    }

    fn check(&self) -> Result<(), String> {
        self.stamp.check_named(&self.package).map_err(|error| {
            format!("{error}. Build, export or reopen the package before playing.")
        })
    }
}

struct Completed {
    report: BuildReport,
    publication: Option<PlayPublication>,
}

fn compile(
    request: &BuildRequest,
    operation: job::Operation,
    context: &job::Context,
) -> Result<Completed, job::Error> {
    let package = match operation {
        job::Operation::Build | job::Operation::Export { expected_index: _ } => Some(&request.out),
        job::Operation::Open => Some(&request.source),
        job::Operation::Recover | job::Operation::Check => None,
    };
    let mut report = job::execute(request, operation, context)?;
    let publication = package.and_then(|path| {
        PlayPublication::capture(path)
            .inspect_err(|error| {
                report
                    .warnings
                    .push(format!("Cannot start Play export: {error}"));
            })
            .ok()
    });
    Ok(Completed {
        report,
        publication,
    })
}

pub struct CompileJob {
    context: job::Context,
    worker: Option<std::thread::JoinHandle<Result<Completed, job::Error>>>,
    pub(super) publication: Option<PlayPublication>,
    output: PathBuf,
    progress: Option<Progress>,
    diagnostics: String,
    pub(super) details_open: bool,
    retain_receipt: bool,
    scope: String,
    member: Option<String>,
    revision: Option<super::document::EditRevision>,
    started: std::time::Instant,
}

impl CompileJob {
    pub(super) fn operation(
        operation: job::Operation,
        source: &Path,
        output: &Path,
    ) -> Result<Self, String> {
        Self::spawn(operation, source, output, None)
    }

    fn spawn(
        operation: job::Operation,
        source: &Path,
        output: &Path,
        level: Option<&str>,
    ) -> Result<Self, String> {
        let scope = match &operation {
            job::Operation::Build => {
                format!("Current level: {}", level.ok_or("Select a level to build")?)
            }
            job::Operation::Export {
                expected_index: Some(_),
            } => "Update opened package / all levels".into(),
            job::Operation::Export {
                expected_index: None,
            } => "Complete project export / all levels".into(),
            job::Operation::Recover | job::Operation::Open => {
                "Complete project source recovery".into()
            }
            job::Operation::Check => "Complete project validation".into(),
        };
        let retain_receipt = matches!(
            operation,
            job::Operation::Build | job::Operation::Export { expected_index: _ }
        );
        // Reserve a core for input, drawing and background visits. Nested workers
        // receive this same budget and cannot reconfigure the editor's pool.
        let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let budget = available
            .saturating_sub(1)
            .clamp(1, crate::map_compiler::MAX_WORKERS);
        let workers = crate::engine::runtime::work::prepare_workers()
            .map_or(budget, |count| count.min(budget));
        let request = BuildRequest {
            source: source.to_owned(),
            project_level: level.map(str::to_owned),
            out: output.to_owned(),
            asset_root: paths::assets()?.to_owned(),
            workers,
            compact: false,
            force: false,
        };
        let context = job::Context::default();
        let worker_context = context.clone();
        let started = std::time::Instant::now();
        let worker = std::thread::Builder::new()
            .name("places-editor-compiler".into())
            .spawn(move || compile(&request, operation, &worker_context))
            .map_err(|error| format!("Could not start compilation: {error}"))?;
        Ok(Self {
            context,
            worker: Some(worker),
            publication: None,
            output: output.to_owned(),
            progress: None,
            diagnostics: String::new(),
            details_open: false,
            retain_receipt,
            scope,
            member: level.map(str::to_owned),
            revision: None,
            started,
        })
    }

    /// Starts one build from already saved project documents. The caller owns
    /// the single job slot and must save/resolve dirty state before calling.
    ///
    /// # Errors
    /// Rejects undeclared levels, escaped/default output paths and launch errors.
    pub fn start(folder: &ProjectFolder, level: &str) -> Result<Self, String> {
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
        Self::spawn(job::Operation::Build, folder.root(), &output, Some(level))
    }

    pub(super) fn captured(mut self, document: Option<&super::Document>) -> Self {
        self.revision = document.map(super::Document::revision);
        self
    }

    pub(super) const fn revision(&self) -> Option<super::document::EditRevision> {
        self.revision
    }

    pub(super) fn member(&self) -> Option<&str> {
        self.member.as_deref()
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
    pub const fn progress(&self) -> Option<&Progress> {
        self.progress.as_ref()
    }

    #[must_use]
    pub fn diagnostics(&self) -> &str {
        &self.diagnostics
    }

    #[must_use]
    pub fn cancelling(&self) -> bool {
        self.context.cancelled()
    }

    pub fn cancel(&self) {
        self.context.cancel();
    }

    /// Progress is sampled. Only joining the owner can confirm publication.
    pub fn poll(&mut self) -> Option<BuildOutcome> {
        if let Some(snapshot) = self.context.snapshot() {
            self.progress = Some(snapshot.into());
        }
        if !self.worker.as_ref()?.is_finished() {
            return None;
        }
        let mut result = match self.worker.take()?.join() {
            Ok(Ok(Completed {
                report,
                publication,
            })) => {
                self.publication = publication;
                self.diagnostics = report.warnings.join("\n");
                BuildOutcome::Succeeded(Box::new(report))
            }
            Ok(Err(job::Error::Cancelled(message))) => {
                self.diagnostics = message;
                BuildOutcome::Cancelled {
                    retained: self.context.retained_artifacts(),
                }
            }
            Ok(Err(job::Error::Failed(message))) => BuildOutcome::Failed(message),
            Err(_) => BuildOutcome::Unconfirmed {
                error: "Compiler thread ended unexpectedly".into(),
                cancelling: self.cancelling(),
            },
        };
        if let Some(progress) = &self.progress
            && let BuildOutcome::Failed(error)
            | BuildOutcome::Unconfirmed {
                error,
                cancelling: _,
            } = &mut result
        {
            // A sampled update can precede the failing stage. Keep the
            // compiler's terminal cause first in Error details and retries.
            use std::fmt::Write as _;
            let _last = write!(
                error,
                "\nLast progress on {} / {}",
                progress.source, progress.stage
            );
        }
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
            BuildOutcome::Cancelled { retained: _ } => return Ok(()),
        };
        let path = paths::user()?
            .diagnostics()
            .join(format!("editor-build-{file}.json"));
        let bytes = serde_json::to_vec_pretty(&serde_json::json!({
            "version": 2_u32,
            "status": status,
            "output": self.output,
            "scope": self.scope,
            "level": self.member,
            "document_revision": self.revision.map(super::document::EditRevision::sequence),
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

impl Drop for CompileJob {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.context.cancel();
            let _result = worker.join();
        }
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
    publication: PlayPublication,
    trace_directory: PathBuf,
    process: CapturedChild,
    tools: ToolPaths,
    level: String,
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
    pub(super) fn start(
        tools: &ToolPaths,
        publication: &PlayPublication,
        level: &str,
    ) -> Result<Self, String> {
        publication.check()?;
        let state_root = play_state_root(&paths::user()?.cache, publication, level);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let trace_directory = state_root.join(format!("behavior-trace-{stamp}"));
        let mut command = tool_command(&tools.game)?;
        let _configured = command
            .arg("--import")
            .arg(&publication.package)
            .stdin(Stdio::null());
        configure_play(&mut command, &state_root);
        Ok(Self {
            process: CapturedChild::spawn(&mut command)?,
            publication: publication.clone(),
            tools: tools.clone(),
            trace_directory,
            level: level.into(),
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
        self.publication.check()?;
        let mut command = tool_command(&self.tools.game)?;
        let _configured = command
            .env("PLACES_LEVEL", &self.level)
            .env("PLACES_EDITOR_PLAY", "1")
            .stdin(Stdio::piped());
        configure_play(&mut command, &self.state_root);
        let _trace = command.env("PLACES_NAV_DEBUG", &self.trace_directory);
        self.process = CapturedChild::spawn(&mut command)?;
        self.phase = PlayPhase::Playing;
        Ok(())
    }
}

fn play_state_root(cache: &Path, publication: &PlayPublication, level: &str) -> PathBuf {
    // Canonical package identity separates projects that use the same source
    // filename, even when their level IDs also match. Encoded OS bytes preserve
    // non-UTF8 native paths; only the resulting portable hash enters the path.
    // A changed development build can retain its release label. The player
    // still enforces ordinary same-version conflict rules within each profile.
    let mut identity = publication.package.as_os_str().as_encoded_bytes().to_vec();
    identity.push(0);
    identity.extend_from_slice(publication.content.as_bytes());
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
        .env_remove("PLACES_PLAY_HERE")
        // The editor and player must never truncate the same diagnostics.
        .env_remove("PLACES_LOAD_TRACE");
    let _state = command.env(paths::STATE_ROOT_ENV, state_root);
    let _config = command.env(paths::CONFIG_ROOT_ENV, state_root.join("config"));
    let _cache = command.env(paths::CACHE_ROOT_ENV, state_root.join("cache"));
}
