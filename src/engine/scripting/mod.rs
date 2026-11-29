//! Bounded project-local Luau.
//!
//! VMs own no OS capabilities; typed host calls enqueue the
//! existing entity actions. A failed call publishes no actions and disables its
//! module until the next fresh map run. See docs/SCRIPTING.md for the contract.

// Luau uses C++ exceptions for ordinary VM failures through mlua callbacks.
// Refuse incompatible profiles before a budget error can terminate the player.
#[cfg(panic = "abort")]
compile_error!(
    "Places Luau requires panic=unwind; panic=abort cannot cross its foreign error boundary safely"
);

mod api;
mod checkpoint;
pub use checkpoint::Checkpoint;
mod campaign;
mod standard;
mod task_value;

pub use campaign::{CampaignProgress, SharedCampaign};

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mlua::{Function, Lua, LuaOptions, StdLib, Table, Value, VmState};
use serde::{Deserialize, Serialize};

use crate::engine::entities::EntityWorld;
use crate::engine::level::{ActionDef, LevelDef};
use crate::engine::project::ProjectPath;

pub const MAX_SOURCE_BYTES: u64 = 65_536;
const MAX_MODULES: usize = 16;
type AutomaticCall = (usize, &'static str);
const AUTOMATIC_SLOTS: usize = MAX_MODULES.saturating_mul(2);
const MAX_TOTAL_BYTES: usize = 524_288;
const VM_BYTES: usize = 2 * 1024 * 1024;
const MAX_HANDLERS: usize = 64;
const MAX_CALLS: usize = 64;
const MAX_ACTIONS: usize = 128;
const MAX_ACTIONS_PER_CALL: usize = 32;
const FRAME_DEADLINE: Duration = Duration::from_millis(8);
const CALL_DEADLINE: Duration = Duration::from_millis(2);
const MAX_NATIVE_CALLS: usize = 256;
const MAX_DIAGNOSTICS: usize = 32;

/// Compiler-owned UTF-8 snapshot, embedded in single-level semantics. No path
/// here is ever opened by the player; stage 7 owns complete project packaging.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptSource {
    pub path: ProjectPath,
    pub source: String,
}

/// # Errors
/// Rejects unsupported export names before any VM or editor mutation.
pub fn validate_handler(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 64
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err(
            "Script handler must contain 1..=64 ASCII letters, digits or underscores".into(),
        );
    }
    Ok(())
}

/// # Errors
/// Validates path roles, uniqueness and aggregate memory before creating VMs.
pub fn validate_sources(level: &LevelDef) -> Result<(), String> {
    if level.scripts.len() > MAX_MODULES || level.script_sources.len() > MAX_MODULES {
        return Err("A map supports at most 16 Luau modules".into());
    }
    let mut seen = BTreeSet::new();
    for path in &level.scripts {
        path.require_role("scripts", "luau")?;
        if !seen.insert(path.as_str().to_ascii_lowercase()) {
            return Err("Duplicate script reference".into());
        }
    }
    seen.clear();
    let mut total = 0usize;
    for script in &level.script_sources {
        script.path.require_role("scripts", "luau")?;
        total = total.saturating_add(script.source.len());
        if script.source.is_empty()
            || u64::try_from(script.source.len()).unwrap_or(u64::MAX) > MAX_SOURCE_BYTES
            || total > MAX_TOTAL_BYTES
            || !seen.insert(script.path.as_str().to_ascii_lowercase())
        {
            return Err(
                "Luau sources require unique paths, 1..=64 KiB each and at most 512 KiB total"
                    .into(),
            );
        }
    }
    Ok(())
}

struct Module {
    path: ProjectPath,
    lua: Lua,
    exports: Table,
    start: Option<Function>,
    update: Option<Function>,
    disabled: bool,
    started: bool,
}

fn error(message: impl Into<String>) -> mlua::Error {
    mlua::Error::RuntimeError(message.into())
}

#[derive(Default)]
struct ExecutionClock {
    interrupts: AtomicUsize,
    deferred_sight_ns: AtomicU64,
}

impl ExecutionClock {
    fn deferred_sight_time(&self) -> Duration {
        Duration::from_nanos(self.deferred_sight_ns.load(Ordering::Relaxed))
    }
}

fn deadline(lua: &Lua, duration: Duration) {
    observed_deadline(lua, duration, Arc::default());
}

fn observed_deadline(lua: &Lua, duration: Duration, clock: Arc<ExecutionClock>) {
    let started = Instant::now();
    lua.set_interrupt(move |_| {
        let count = clock.interrupts.fetch_add(1, Ordering::Relaxed);
        if count >= 20_000
            || started
                .elapsed()
                .saturating_sub(clock.deferred_sight_time())
                >= duration
        {
            return Err(error("Luau execution budget exhausted"));
        }
        Ok(VmState::Continue)
    });
}

impl Module {
    fn load(source: &ScriptSource) -> mlua::Result<Self> {
        if source.source.is_empty() || source.source.len() > 65_536 {
            return Err(error("Script source requires 1..=64 KiB"));
        }
        let lua = Lua::new_with(
            StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::UTF8,
            LuaOptions::default(),
        )?;
        let _previous = lua.set_memory_limit(VM_BYTES)?;
        // Protected calls/coroutines could catch an interrupt or retain suspended
        // host calls. Dynamic code loading and debugging are not map capabilities.
        for name in [
            "pcall",
            "xpcall",
            "coroutine",
            "require",
            "load",
            "loadstring",
            "loadfile",
            "dofile",
            "collectgarbage",
            "getfenv",
            "setfenv",
            "print",
            "warn",
            "os",
            "io",
            "debug",
            "package",
        ] {
            lua.globals().set(name, Value::Nil)?;
        }
        // Pattern matching may spend quadratic native work without VM
        // interrupts. Keep simple bounded string operations, omit patterns.
        let strings: Table = lua.globals().get("string")?;
        for name in ["find", "match", "gmatch", "gsub", "split"] {
            strings.set(name, Value::Nil)?;
        }
        standard::bound(&lua)?;
        lua.sandbox(true)?;
        // Text compilation has a separate bounded input contract. Start the
        // cooperative execution window only when the compiled chunk can run.
        let initialize = lua
            .load(&source.source)
            .set_name(source.path.as_str())
            .set_mode(mlua::chunk::ChunkMode::Text)
            .into_function()?;
        deadline(&lua, Duration::from_millis(10));
        let exports: Table = initialize.call(())?;
        lua.remove_interrupt();
        if exports.metatable().is_some() {
            return Err(error("Export table cannot have a metatable"));
        }
        let mut count = 0usize;
        for pair in exports.pairs::<Value, Value>() {
            let (key, value) = pair?;
            let (Value::String(name), Value::Function(_)) = (key, value) else {
                return Err(error("Module exports require string names and functions"));
            };
            validate_handler(&name.to_str()?).map_err(error)?;
            count = count.saturating_add(1);
            if count > MAX_HANDLERS {
                return Err(error("Too many exported handlers (maximum 64)"));
            }
        }
        exports.set_readonly(true);
        let start = exports.raw_get("start")?;
        let update = exports.raw_get("update")?;
        Ok(Self {
            path: source.path.clone(),
            lua,
            exports,
            start,
            update,
            disabled: false,
            started: false,
        })
    }
}

/// Executes bounded module initialization, validates exports, then drops every
/// VM. This is a compiler/editor check, never a full game or map bake.
/// # Errors
/// Reports source path, line and bounded VM/contract diagnostics.
pub fn check(sources: &[ScriptSource]) -> Result<(), String> {
    if sources.len() > MAX_MODULES
        || sources
            .iter()
            .map(|s| s.source.len())
            .fold(0usize, usize::saturating_add)
            > MAX_TOTAL_BYTES
    {
        return Err("Script source budget exceeded".into());
    }
    for source in sources {
        let _module =
            Module::load(source).map_err(|e| diagnostic(source.path.as_str(), "load", &e))?;
    }
    Ok(())
}

/// # Errors
/// Returns bounded, sorted exports for editor linking without retaining a VM.
pub fn handlers(source: &ScriptSource) -> Result<Vec<String>, String> {
    let module = Module::load(source).map_err(|e| diagnostic(source.path.as_str(), "load", &e))?;
    let mut names = module
        .exports
        .pairs::<String, Function>()
        .map(|pair| pair.map(|(name, _)| name))
        .collect::<mlua::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    names.sort();
    Ok(names)
}

/// Validates a selected compiler snapshot and every linked export before baking.
/// # Errors
/// Reports unavailable modules/handlers or bounded initialization failures.
pub fn check_level(level: &LevelDef) -> Result<(), String> {
    validate_sources(level)?;
    let mut exports = std::collections::BTreeMap::new();
    for source in &level.script_sources {
        drop(exports.insert(source.path.as_str(), handlers(source)?));
    }
    if level.saving {
        for (path, names) in &exports {
            if !["checkpoint_state", "restore_state"]
                .iter()
                .all(|hook| names.iter().any(|name| name == hook))
            {
                return Err(format!(
                    "{path}: saving-enabled scripts require checkpoint_state and restore_state hooks"
                ));
            }
        }
    }
    for (path, handler) in crate::engine::loader::script_calls(level) {
        if !exports
            .get(path.as_str())
            .is_some_and(|names| names.iter().any(|name| name == handler))
        {
            return Err(format!(
                "{} / {handler}: linked handler unavailable",
                path.as_str()
            ));
        }
    }
    validate_compiled_sources(level)
}

/// # Errors
/// A player package must carry every referenced module; it cannot read local files.
pub fn validate_compiled_sources(level: &LevelDef) -> Result<(), String> {
    for path in level.scripts.iter().chain(
        crate::engine::loader::script_calls(level)
            .iter()
            .map(|(path, _)| *path),
    ) {
        if !level
            .script_sources
            .iter()
            .any(|source| source.path == *path)
        {
            return Err(format!("Missing compiled script {}", path.as_str()));
        }
    }
    Ok(())
}

/// Enforces the negotiated package capability before any module executes.
/// # Errors
/// Scripted semantics require `luau-v1` and complete embedded sources.
pub(crate) fn validate_package_sources(
    level: &LevelDef,
    capabilities: &[String],
) -> Result<(), String> {
    validate_compiled_sources(level)?;
    if !level.script_sources.is_empty()
        && !capabilities
            .iter()
            .any(|capability| capability == "luau-v1")
    {
        return Err("Scripted package must declare luau-v1".into());
    }
    Ok(())
}

fn trace_invocation(path: &ProjectPath, handler: &str, elapsed: Duration, native_calls: usize) {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static SAMPLES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let enabled = ENABLED.get_or_init(|| {
        std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_SCRIPT_TRACE").as_deref() == Ok("1")
    });
    if *enabled && SAMPLES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 64 {
        crate::engine::logging::info(format!(
            "[script-timing] path={} handler={handler} total_setup_vm_ms={:.6} native_calls={native_calls}",
            path.as_str(),
            elapsed.as_secs_f64() * 1000.0_f64
        ));
    }
}

fn diagnostic(path: &str, handler: &str, problem: &impl std::fmt::Display) -> String {
    // Error strings can contain script-controlled payloads; retain bounded,
    // printable diagnostics in the editor and native log.
    format!("{path} / {handler}: {problem}")
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(512)
        .collect()
}

#[derive(Default)]
pub struct ScriptRuntime {
    sources: Vec<ScriptSource>,
    modules: Vec<Module>,
    diagnostics: Vec<String>,
    admission_failed: bool,
    points: BTreeSet<String>,
    groups: BTreeSet<String>,
    calls: usize,
    actions: usize,
    elapsed: Duration,
    frame_prepared: bool,
    next_automatic_module: usize,
}

impl ScriptRuntime {
    #[must_use]
    pub fn new(level: &LevelDef) -> Self {
        if let Err(problem) = validate_sources(level) {
            let mut invalid = Self {
                admission_failed: true,
                ..Self::default()
            };
            invalid.note(problem);
            return invalid;
        }
        let mut runtime = Self {
            sources: level.script_sources.clone(),
            points: level
                .spawn_points
                .iter()
                .map(|point| point.id.clone())
                .collect(),
            groups: level.physics_reset_groups().map(str::to_string).collect(),
            ..Self::default()
        };
        runtime.reload();
        runtime
    }

    fn note(&mut self, message: String) {
        if self.diagnostics.len() < MAX_DIAGNOSTICS {
            crate::engine::logging::warn(format!("[luau] {message}"));
            self.diagnostics.push(message);
        }
    }

    /// Recreates globals, closures, disabled status and diagnostics. No old
    /// callbacks, userdata or coroutine references survive a replay/reset.
    pub fn reload(&mut self) {
        self.modules.clear();
        self.diagnostics.clear();
        self.admission_failed = false;
        self.reset_budget();
        self.frame_prepared = false;
        self.next_automatic_module = 0;
        if self.sources.len() > MAX_MODULES {
            self.admission_failed = true;
            self.note("Luau module budget exceeded".into());
            return;
        }
        for source in self.sources.clone() {
            match Module::load(&source) {
                Ok(module) => self.modules.push(module),
                Err(problem) => {
                    self.admission_failed = true;
                    self.note(diagnostic(source.path.as_str(), "load", &problem));
                }
            }
        }
    }

    /// Input handlers and simulation share one fresh budget for a presented frame.
    pub(crate) const fn begin_frame(&mut self) {
        self.reset_budget();
        self.frame_prepared = true;
    }

    pub const fn begin_tick(&mut self) {
        if !self.frame_prepared {
            self.reset_budget();
        }
        self.frame_prepared = false;
    }

    const fn reset_budget(&mut self) {
        self.calls = 0;
        self.actions = 0;
        self.elapsed = Duration::ZERO;
    }

    /// A resumable callback needs its full allowance before entering Luau.
    /// Once it runs, closure mutations and genuine VM failures cannot be retried.
    pub(crate) fn has_callback_budget(&self) -> bool {
        self.has_full_allowance(false)
    }

    fn has_full_allowance(&self, reserve_following_call: bool) -> bool {
        let extra_actions = if reserve_following_call {
            MAX_ACTIONS_PER_CALL
        } else {
            0
        };
        let extra_time = if reserve_following_call {
            CALL_DEADLINE
        } else {
            Duration::ZERO
        };
        self.calls
            .saturating_add(usize::from(reserve_following_call))
            < MAX_CALLS
            && MAX_ACTIONS.saturating_sub(self.actions)
                >= MAX_ACTIONS_PER_CALL.saturating_add(extra_actions)
            && self.elapsed
                <= FRAME_DEADLINE.saturating_sub(CALL_DEADLINE.saturating_add(extra_time))
    }

    pub(crate) fn defer_linked_call(&self, path: &ProjectPath, resumable: bool) -> bool {
        let available = if resumable {
            self.has_callback_budget()
        } else {
            // Ordinary event links keep the original partial frame allowance.
            self.calls < MAX_CALLS && self.actions < MAX_ACTIONS && self.elapsed < FRAME_DEADLINE
        };
        self.linked_call_blocked(path, available)
    }

    pub(crate) fn defer_resumable_call(
        &self,
        path: &ProjectPath,
        reserve_following_call: bool,
    ) -> bool {
        self.linked_call_blocked(path, self.has_full_allowance(reserve_following_call))
    }

    fn linked_call_blocked(&self, path: &ProjectPath, available: bool) -> bool {
        !available
            && self
                .modules
                .iter()
                .any(|module| module.path == *path && !module.disabled)
    }

    #[must_use]
    pub(crate) const fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// Disabled modules cannot invoke host queries until an explicit reload.
    #[must_use]
    pub(crate) fn has_enabled_modules(&self) -> bool {
        self.modules.iter().any(|module| !module.disabled)
    }

    /// True after rejected module admission or a VM failure disabled a module.
    /// Informational host notices remain diagnostics without becoming failures.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.admission_failed || self.modules.iter().any(|module| module.disabled)
    }

    #[must_use]
    pub fn diagnostics(&self) -> &[String] {
        &self.diagnostics
    }

    /// Named exported handlers. Host actions are staged atomically and only
    /// returned after successful execution; effects read pre-call world state.
    pub fn call(
        &mut self,
        path: &ProjectPath,
        handler: &str,
        world: &EntityWorld,
        subject: Option<&str>,
        origin: Option<glam::Vec3>,
        delta: f32,
    ) -> Vec<ActionDef> {
        let Some(index) = self.modules.iter().position(|module| module.path == *path) else {
            self.admission_failed = true;
            self.note(format!("{}: script unavailable", path.as_str()));
            return Vec::new();
        };
        self.call_index(index, handler, world, subject, origin, delta)
    }

    /// Automatic tokens avoid path allocation/search; execution still rechecks
    /// disabled state and budgets before constructing scoped capabilities.
    pub(crate) fn call_index(
        &mut self,
        index: usize,
        handler: &str,
        world: &EntityWorld,
        subject: Option<&str>,
        origin: Option<glam::Vec3>,
        delta: f32,
    ) -> Vec<ActionDef> {
        let Some(module) = self.modules.get_mut(index) else {
            return Vec::new();
        };
        if module.disabled {
            return Vec::new();
        }
        if self.calls >= MAX_CALLS || self.actions >= MAX_ACTIONS || self.elapsed >= FRAME_DEADLINE
        {
            module.disabled = true;
            let message = format!(
                "{} / {handler}: per-frame script budget exhausted; module disabled",
                module.path.as_str()
            );
            self.note(message);
            return Vec::new();
        }
        self.calls = self.calls.saturating_add(1);
        let started = Instant::now();
        let queue = Mutex::new(Vec::new());
        let notices = Mutex::new(Vec::new());
        let completion = Cell::new(campaign::CampaignChange::None);
        let native_calls = Cell::new(0usize);
        // The host-call count still bounds every actor read. Charge execution
        // time as before: deferred pre-script geometry rays are engine work.
        let clock = Arc::<ExecutionClock>::default();
        let remaining = MAX_ACTIONS
            .saturating_sub(self.actions)
            .min(MAX_ACTIONS_PER_CALL);
        let result = module.lua.scope(|scope| {
            let host = api::host(
                &module.lua,
                scope,
                world,
                &queue,
                &notices,
                &self.points,
                &self.groups,
                &native_calls,
                &clock.deferred_sight_ns,
                &completion,
                remaining,
            )?;
            let event = module.lua.create_table()?;
            event.set("subject", subject)?;
            event.set("dt", delta)?;
            if let Some((kind, key, actor)) = world.script_event_context() {
                event.set("kind", kind)?;
                event.set("key", key)?;
                event.set("actor", actor)?;
            }
            if let Some(position) = origin {
                event.set("x", position.x)?;
                event.set("y", position.y)?;
                event.set("z", position.z)?;
            }
            event.set_readonly(true);
            let cached = match handler {
                "start" => module.start.as_ref(),
                "update" => module.update.as_ref(),
                _ => None,
            };
            let function: Function = cached
                .cloned()
                .map_or_else(|| module.exports.raw_get(handler), Ok)?;
            // Building the scoped capability/event tables is host setup, not
            // script execution. Its cost still counts against the frame total.
            observed_deadline(
                &module.lua,
                CALL_DEADLINE.min(FRAME_DEADLINE.saturating_sub(self.elapsed)),
                Arc::clone(&clock),
            );
            function.call::<()>((host, event))
        });
        module.lua.remove_interrupt();
        let invocation_elapsed = started.elapsed();
        let charged_elapsed = invocation_elapsed.saturating_sub(clock.deferred_sight_time());
        self.elapsed = self.elapsed.saturating_add(charged_elapsed);
        trace_invocation(
            &module.path,
            handler,
            invocation_elapsed,
            native_calls.get(),
        );
        if let Err(problem) = result {
            module.disabled = true;
            let message = diagnostic(module.path.as_str(), handler, &problem);
            self.note(message);
            return Vec::new();
        }
        if completion.get() != campaign::CampaignChange::None {
            let committed = campaign::commit(world, completion.get());
            if let Err(problem) = committed {
                module.disabled = true;
                self.note(problem);
                return Vec::new();
            }
        }
        for message in notices.into_inner().into_iter().flatten() {
            self.note(message);
        }
        let actions = queue.into_inner().unwrap_or_default();
        self.actions = self.actions.saturating_add(actions.len());
        actions
    }

    pub(crate) fn resource_snapshot(&self) -> serde_json::Value {
        serde_json::json!({"modules":self.modules.len(),"frame_calls":self.calls,"frame_actions":self.actions,"frame_ms":self.elapsed.as_secs_f64()*1000.0_f64,"vm_bytes":self.modules.iter().map(|module|module.lua.used_memory()).fold(0_usize,usize::saturating_add)})
    }

    /// Modules may export one optional on-demand guidance handler.
    #[must_use]
    pub fn hints(&self) -> Vec<ProjectPath> {
        self.modules
            .iter()
            .filter(|module| {
                !module.disabled
                    && module.started
                    && module
                        .exports
                        .raw_get::<Value>("hint")
                        .is_ok_and(|value| matches!(value, Value::Function(_)))
            })
            .map(|module| module.path.clone())
            .collect()
    }

    /// Resume the first missed module with this tick's inputs, then wrap once.
    /// A start is consumed only when its callback is admitted.
    pub(crate) fn automatic(&mut self) -> [Option<AutomaticCall>; AUTOMATIC_SLOTS] {
        let mut handlers = [None; AUTOMATIC_SLOTS];
        let mut next = 0_usize;
        let count = self.modules.len();
        for index in (0..count)
            .cycle()
            .skip(self.next_automatic_module)
            .take(count)
        {
            let Some(module) = self.modules.get_mut(index) else {
                continue;
            };
            if module.disabled {
                continue;
            }
            if !module.started {
                if module.start.is_some() {
                    if let Some(slot) = handlers.get_mut(next) {
                        *slot = Some((index, "start"));
                        next = next.saturating_add(1);
                    }
                } else {
                    module.started = true;
                }
            }
            if module.update.is_some()
                && let Some(slot) = handlers.get_mut(next)
            {
                *slot = Some((index, "update"));
                next = next.saturating_add(1);
            }
        }
        self.next_automatic_module = 0;
        handlers
    }

    pub(crate) fn call_automatic(
        &mut self,
        index: usize,
        handler: &str,
        world: &EntityWorld,
        delta: f32,
        reserve_following_call: bool,
    ) -> Option<Vec<ActionDef>> {
        let module = self.modules.get_mut(index)?;
        if module.disabled {
            return Some(Vec::new());
        }
        if !self.has_full_allowance(reserve_following_call) {
            self.next_automatic_module = index;
            return None;
        }
        if handler == "start"
            && let Some(starting) = self.modules.get_mut(index)
        {
            starting.started = true;
        }
        Some(self.call_index(index, handler, world, None, None, delta))
    }
}

#[cfg(test)]
#[path = "../tests/scripting_boundary.rs"]
mod tests;
