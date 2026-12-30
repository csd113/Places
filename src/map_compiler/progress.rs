//! One compiler job owns its counters, cancellation and current operation.
//! Terminal display and signals are optional and belong to the CLI session.

use std::fmt::Write;
use std::io::{self, IsTerminal};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::engine::progress::{Counter, Reporter};
pub(crate) use crate::engine::progress::{check_cancelled, stage};

const TICK: Duration = Duration::from_millis(100);
const PLAIN_INTERVAL: Duration = Duration::from_secs(10);

/// CLI progress policy; all modes preserve stdout and diagnostic messages.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// Redraw on a capable stderr terminal, otherwise emit plain stage lines.
    #[default]
    Auto,
    /// Emit plain stage lines and sparse work updates.
    Plain,
    /// Suppress progress, retaining errors and opt-in telemetry.
    Off,
}

struct Current {
    source: String,
    stage: String,
    started: Instant,
    work: Option<Arc<Counter>>,
    last_plain: Instant,
    last_count: usize,
    last_interrupted: bool,
}

struct State {
    current: Mutex<Option<Current>>,
    cancelled: Arc<AtomicBool>,
    cancellation_observed: AtomicBool,
    cleanup_incomplete: AtomicBool,
    workers: AtomicUsize,
    stopped: AtomicBool,
    mode: Mode,
    terminal: bool,
}

/// A point-in-time view of the current compiler pass, without terminal formatting.
pub struct Snapshot {
    /// Current source and explicit selected level label.
    pub source: String,
    /// The operation currently running.
    pub stage: String,
    /// Time since this source started compiling.
    pub elapsed: Duration,
    /// Completed work and its real denominator; absent for uncounted operations.
    pub work: Option<WorkCount>,
}

/// Completed work in one pass, never an estimate of whole-build progress.
pub struct WorkCount {
    /// Finished items, clamped to the pass total.
    pub completed: usize,
    /// Number of items in this pass.
    pub total: usize,
    /// Human-readable item name.
    pub unit: &'static str,
}

impl Current {
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            source: self.source.clone(),
            stage: self.stage.clone(),
            elapsed: self.started.elapsed(),
            work: self.work.as_ref().map(|counter| WorkCount {
                completed: counter.done.load(Ordering::Relaxed).min(counter.total),
                total: counter.total,
                unit: counter.unit,
            }),
        }
    }
}

#[derive(Debug)]
pub(crate) enum Failure<E = String> {
    Failed(E),
    Cancelled(E),
}

impl<E: std::fmt::Display> std::fmt::Display for Failure<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(error) | Self::Cancelled(error) => error.fmt(formatter),
        }
    }
}

/// A single independently cancellable job. Cloning shares the observer,
/// never the worker or a terminal signal handler.
#[derive(Clone)]
pub(crate) struct Context {
    state: Arc<State>,
}

impl Default for Context {
    fn default() -> Self {
        Self::with_cancellation(Arc::default())
    }
}

impl Context {
    pub(crate) fn with_cancellation(cancelled: Arc<AtomicBool>) -> Self {
        Self::new(cancelled, Mode::Off, false)
    }

    fn new(cancelled: Arc<AtomicBool>, mode: Mode, terminal: bool) -> Self {
        Self {
            state: Arc::new(State {
                current: Mutex::new(None),
                cancelled,
                cancellation_observed: AtomicBool::new(false),
                cleanup_incomplete: AtomicBool::new(false),
                workers: AtomicUsize::new(1),
                stopped: AtomicBool::new(false),
                mode,
                terminal,
            }),
        }
    }

    pub(crate) fn cancel(&self) {
        self.state.cancelled.store(true, Ordering::Relaxed);
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::Relaxed)
    }

    pub(crate) fn retained_artifacts(&self) -> bool {
        self.state.cleanup_incomplete.load(Ordering::Relaxed)
    }

    pub(crate) fn snapshot(&self) -> Option<Snapshot> {
        self.state
            .current
            .lock()
            .ok()?
            .as_ref()
            .map(Current::snapshot)
    }

    pub(super) fn run<T>(
        &self,
        source: &Path,
        selected: Option<&str>,
        workers: usize,
        operation: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, Failure> {
        let observer: Arc<dyn Reporter> = self.state.clone();
        let _binding = crate::engine::progress::subscribe(observer).map_err(Failure::Failed)?;
        let _admission = crate::engine::resources::enter(Some(
            crate::engine::resources::DecodeBudget::new(Arc::clone(&self.state.cancelled)),
        ));
        self.state
            .cleanup_incomplete
            .store(false, Ordering::Relaxed);
        let scope = self.scope(source, selected);
        self.state.workers.store(workers, Ordering::Relaxed);
        let result = self
            .state
            .classify(check_cancelled().and_then(|()| operation()));
        scope.finish(&result);
        result
    }

    pub(super) fn member<T>(
        &self,
        source: &Path,
        id: &str,
        operation: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let scope = self.scope(source, Some(id));
        let result = operation();
        scope.finish(&self.state.classify(result.as_ref()));
        result
    }

    fn scope(&self, source: &Path, selected: Option<&str>) -> BuildScope<'_> {
        let name = source
            .file_name()
            .unwrap_or(source.as_os_str())
            .to_string_lossy();
        let label = selected.map_or_else(|| name.to_string(), |level| format!("{name} / {level}"));
        let previous = self.state.current.lock().ok().and_then(|mut current| {
            let now = Instant::now();
            current.replace(Current {
                source: label,
                stage: "reading and validating source".into(),
                started: now,
                work: None,
                last_plain: now,
                last_count: 0,
                last_interrupted: false,
            })
        });
        self.state.refresh(true);
        BuildScope {
            state: Some(&self.state),
            previous,
        }
    }
}

/// Only the CLI installs Ctrl-C and manages terminal rendering.
pub struct Session {
    context: Context,
    display: Option<JoinHandle<()>>,
}

impl Session {
    /// Starts feedback and installs cooperative Ctrl-C handling once per CLI.
    /// # Errors
    /// Returns an error if signal handling or the display thread cannot start.
    pub fn start(mode: Mode) -> Result<Self, String> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let signal_flag = Arc::clone(&cancelled);
        ctrlc::set_handler(move || signal_flag.store(true, Ordering::Relaxed))
            .map_err(|error| format!("could not install Ctrl-C handling: {error}"))?;
        let terminal = use_terminal(
            mode,
            io::stderr().is_terminal(),
            std::env::var("TERM").as_deref().ok(),
            std::env::var_os("CI").is_some(),
        );
        let context = Context::new(cancelled, mode, terminal);
        let display = if mode == Mode::Off {
            None
        } else {
            let state = Arc::clone(&context.state);
            Some(
                std::thread::Builder::new()
                    .name("compiler-progress".into())
                    .spawn(move || {
                        while !state.stopped.load(Ordering::Relaxed) {
                            state.refresh(false);
                            std::thread::park_timeout(TICK);
                        }
                    })
                    .map_err(|error| format!("could not start compiler progress: {error}"))?,
            )
        };
        Ok(Self { context, display })
    }

    pub(super) const fn context(&self) -> &Context {
        &self.context
    }

    pub(super) fn cancellation_token(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.context.state.cancelled)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.context.state.stopped.store(true, Ordering::Relaxed);
        if let Some(display) = self.display.take() {
            display.thread().unpark();
            let _joined = display.join();
        }
        if self.context.state.terminal {
            crate::engine::logging::progress_line(None);
        }
    }
}

fn use_terminal(mode: Mode, tty: bool, term: Option<&str>, ci: bool) -> bool {
    mode == Mode::Auto && tty && !matches!(term, Some("dumb" | "")) && !ci
}

/// A project member's stages temporarily replace the overall operation.
struct BuildScope<'a> {
    state: Option<&'a State>,
    previous: Option<Current>,
}

impl BuildScope<'_> {
    fn finish<T, E>(mut self, result: &Result<T, Failure<E>>) {
        self.complete(match result {
            Ok(_) => "complete",
            Err(Failure::Cancelled(_)) => "interrupted",
            Err(Failure::Failed(_)) => "failed",
        });
    }

    fn complete(&mut self, status: &str) {
        if let Some(state) = self.state.take()
            && let Ok(mut current) = state.current.lock()
            && let Some(build) = current.take()
        {
            *current = self.previous.take();
            if state.terminal {
                crate::engine::logging::progress_line(None);
            }
            if state.mode != Mode::Off {
                crate::engine::logging::warn(format_args!(
                    "[compile {}] {}: {status}",
                    elapsed(build.started.elapsed()),
                    ascii(&build.source)
                ));
            }
        }
    }
}

impl Drop for BuildScope<'_> {
    fn drop(&mut self) {
        self.complete("failed");
    }
}

/// Adapts neutral worker feedback to this compiler session's display policy.
impl Reporter for State {
    fn stage(&self, label: &str) {
        self.update(label, None);
    }

    fn start_work(&self, label: &str, total: usize, unit: &'static str) -> Option<Arc<Counter>> {
        if total == 0 {
            self.stage(label);
            return None;
        }
        let counter = Arc::new(Counter {
            done: AtomicUsize::new(0),
            total,
            unit,
        });
        self.update(label, Some(Arc::clone(&counter)));
        Some(counter)
    }

    fn refresh(&self) {
        self.refresh(true);
    }

    fn worker_limit(&self) -> Option<usize> {
        Some(self.workers.load(Ordering::Relaxed))
    }

    fn cleanup_incomplete(&self) {
        self.cleanup_incomplete.store(true, Ordering::Relaxed);
    }

    fn cancellation_observed(&self) {
        self.cancellation_observed.store(true, Ordering::Relaxed);
    }

    fn cancellation_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }
}

impl State {
    // Only a checkpoint can interrupt work. A later request cannot undo a
    // published or verified result, or turn an unrelated error into a cancel.
    fn classify<T, E>(&self, result: Result<T, E>) -> Result<T, Failure<E>> {
        result.map_err(|error| {
            if self.cancellation_observed.load(Ordering::Relaxed) {
                Failure::Cancelled(error)
            } else {
                Failure::Failed(error)
            }
        })
    }

    fn update(&self, label: &str, counter: Option<Arc<Counter>>) {
        if let Ok(mut current) = self.current.lock()
            && let Some(build) = current.as_mut()
        {
            label.clone_into(&mut build.stage);
            build.work = counter;
            build.last_count = 0;
        }
        self.refresh(true);
    }

    fn refresh(&self, force: bool) {
        if self.mode == Mode::Off {
            return;
        }
        if let Ok(mut current) = self.current.lock()
            && let Some(build) = current.as_mut()
        {
            let done = build
                .work
                .as_ref()
                .map_or(0, |work| work.done.load(Ordering::Relaxed));
            let interrupted = self.cancelled.load(Ordering::Relaxed);
            if self.terminal {
                let width = terminal_size::terminal_size_of(io::stderr())
                    .map_or(80, |(terminal_size::Width(columns), _height)| {
                        usize::from(columns)
                    });
                crate::engine::logging::progress_line(Some(frame(
                    build,
                    width.saturating_sub(1),
                    interrupted,
                )));
            } else if force
                || interrupted != build.last_interrupted
                || (build.last_plain.elapsed() >= PLAIN_INTERVAL && done != build.last_count)
            {
                crate::engine::logging::warn(frame(build, usize::MAX, interrupted));
                build.last_plain = Instant::now();
                build.last_count = done;
                build.last_interrupted = interrupted;
            }
        }
    }
}

fn elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn ascii(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_ascii() && !character.is_control() {
                character
            } else {
                '?'
            }
        })
        .collect()
}

fn clipped(text: &str, width: usize) -> String {
    if text.len() <= width {
        return text.into();
    }
    let mut shortened: String = text.chars().take(width.saturating_sub(1)).collect();
    if width > 0 {
        shortened.push('~');
    }
    shortened
}

fn frame(build: &Current, width: usize, interrupted: bool) -> String {
    let clock = if width == usize::MAX {
        format!("[compile {}]", elapsed(build.started.elapsed()))
    } else {
        format!("[{}]", elapsed(build.started.elapsed()))
    };
    let label = if interrupted {
        "cancellation requested".into()
    } else {
        ascii(&build.stage)
    };
    let mut tail = String::new();
    if !interrupted && let Some(work) = &build.work {
        let done = work.done.load(Ordering::Relaxed).min(work.total);
        let percent = usize::try_from(
            u128::try_from(done)
                .unwrap_or(u128::MAX)
                .saturating_mul(100)
                .checked_div(u128::try_from(work.total).unwrap_or(1))
                .unwrap_or(0),
        )
        .unwrap_or(100);
        tail = if width < 72 {
            format!(" {done}/{} ({percent}%)", work.total)
        } else {
            format!(" {done}/{} {} ({percent}%)", work.total, work.unit)
        };
        if (72..=240).contains(&width) {
            let filled = percent.saturating_mul(10) / 100;
            let _bar = write!(
                tail,
                " [{}{}]",
                "#".repeat(filled),
                "-".repeat(10_usize.saturating_sub(filled))
            );
        }
    }
    // Keep the stage/count visible before the filename at narrow widths; leave
    // one terminal column unused to avoid automatic line wrapping.
    let core = format!("{clock} {label}{tail}");
    let full = format!("{clock} {} | {label}{tail}", ascii(&build.source));
    if full.len() <= width {
        full
    } else if core.len() <= width {
        core
    } else {
        let budget = width.saturating_sub(clock.len().saturating_add(tail.len()).saturating_add(1));
        clipped(&format!("{clock} {}{tail}", clipped(&label, budget)), width)
    }
}
