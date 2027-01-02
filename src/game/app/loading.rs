//! One bounded CPU worker that decodes compiled map packages; SDL and GPU
//! installation remain owned by the frame loop.
//!
//! Texture and material resolution can overlap decoding the single world.
//! Collision and navigation are prepared by the map compiler. The worker
//! builds the ray acceleration structure from validated geometry at load.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use super::elevator_cargo::VisitOwners;
use crate::engine::loader::{LevelEntry, LevelManager, LevelSourceType, LoadedLevel};
use crate::engine::package::collision::CompiledCollision;
use crate::engine::package::world::{PackageFileIdentity, PackageRevision, PlayInputs};
use crate::engine::perf::loading::LoadTrace;
use crate::engine::props::PropAssets;
use crate::engine::render::{CharacterScene, LevelBuild};
use crate::game::CollisionWorld;

/// Where one preparation stands, for the loading screen and the load trace.
///
/// Reading overlaps geometry decoding with resolution of material images.
/// Geometry marks the join point before installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    Queued = 0,
    Reading = 1,
    Geometry = 2,
    Collision = 3,
    Characters = 4,
    Visibility = 5,
    Ready = 6,
}
impl Phase {
    const fn as_byte(self) -> u8 {
        match self {
            Self::Queued => 0,
            Self::Reading => 1,
            Self::Geometry => 2,
            Self::Collision => 3,
            Self::Characters => 4,
            Self::Visibility => 5,
            Self::Ready => 6,
        }
    }

    const fn from_byte(value: u8) -> Self {
        match value {
            1 => Self::Reading,
            2 => Self::Geometry,
            3 => Self::Collision,
            4 => Self::Characters,
            5 => Self::Visibility,
            6 => Self::Ready,
            _ => Self::Queued,
        }
    }
}

/// Package revision captured when a request is created.
#[derive(Clone, Debug)]
pub struct SourceIdentity {
    revision: Option<PackageRevision>,
    exact_path: Option<PathBuf>,
    observed: Option<PackageFileIdentity>,
    probe_checkpoint: bool,
}

impl SourceIdentity {
    fn capture(entry: &LevelEntry) -> Self {
        Self {
            revision: None,
            exact_path: None,
            observed: PackageFileIdentity::capture(&entry.path).ok(),
            probe_checkpoint: false,
        }
    }

    fn matches(&self, other: &Self) -> bool {
        if self.probe_checkpoint != other.probe_checkpoint || self.exact_path != other.exact_path {
            return false;
        }
        if self.exact_path.is_some() {
            return self.revision.is_some() && self.revision == other.revision;
        }
        // Unix includes device, inode and nanosecond change time. Windows
        // still does not promote ordinary requests from file metadata.
        cfg!(unix) && self.observed.is_some() && self.observed == other.observed
    }

    fn check_revision(&self, revision: &PackageRevision) -> Result<(), String> {
        if self
            .revision
            .as_ref()
            .is_some_and(|expected| expected != revision)
            || self
                .observed
                .as_ref()
                .is_some_and(|file| !revision.matches_file(file))
        {
            return Err("Map package changed before preparation; select the level again".into());
        }
        Ok(())
    }
}

/// What the frame loop asks the worker to prepare.
#[derive(Clone)]
pub enum Source {
    /// One discovered package, with the content identity captured when this
    /// request value was created.
    Entry(LevelEntry, SourceIdentity),
    /// The resident definition and materials for a change in texture budget.
    Retained(Arc<LoadedLevel>, SourceIdentity),
}
impl Source {
    /// A discovered-package request that snapshots the package identity now.
    #[must_use]
    pub fn entry(entry: LevelEntry) -> Self {
        let identity = SourceIdentity::capture(&entry);
        Self::Entry(entry, identity)
    }

    pub(super) fn explore(entry: LevelEntry) -> Self {
        let mut identity = SourceIdentity::capture(&entry);
        identity.probe_checkpoint = true;
        Self::Entry(entry, identity)
    }

    pub(super) fn exact(entry: LevelEntry, revision: PackageRevision) -> Self {
        let canonical = entry.path.clone();
        Self::exact_at(entry, revision, canonical)
    }

    pub(super) const fn exact_at(
        entry: LevelEntry,
        revision: PackageRevision,
        canonical: PathBuf,
    ) -> Self {
        Self::Entry(
            entry,
            SourceIdentity {
                revision: Some(revision),
                exact_path: Some(canonical),
                observed: None,
                probe_checkpoint: false,
            },
        )
    }

    pub(super) fn matches_checkpoint(
        &self,
        path: &Path,
        level: &str,
        revision: &PackageRevision,
    ) -> bool {
        matches!(self, Self::Entry(entry, identity) if
            identity.exact_path.as_deref() == Some(path) && identity.revision.as_ref() == Some(revision)
                && entry.path == path && entry.id == level)
    }

    /// A retained-world request that snapshots the package identity now.
    #[must_use]
    pub fn retained(loaded: Arc<LoadedLevel>) -> Self {
        let identity = SourceIdentity::capture(&loaded.entry);
        Self::Retained(loaded, identity)
    }

    pub fn level_id(&self) -> &str {
        match self {
            Self::Entry(entry, _) => &entry.id,
            Self::Retained(loaded, _) => &loaded.level.id,
        }
    }

    /// True when both requests name the same world content.
    ///
    /// Independently captured file revisions keep requests after a file edit
    /// or replacement from promoting an earlier preparation.
    ///
    /// This coalesces in-flight requests only; retained-build reuse is the
    /// worker cache's decision.
    #[must_use]
    pub fn same_preparation(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Entry(a, a_identity), Self::Entry(b, b_identity)) => {
                a == b && a_identity.matches(b_identity)
            }
            (Self::Retained(a, a_identity), Self::Retained(b, b_identity)) => {
                a.entry == b.entry && a_identity.matches(b_identity)
            }
            _ => false,
        }
    }
}

/// A package, member identity and current gameplay inputs.
pub struct Request {
    pub(super) recordings: Option<crate::engine::audio::RecordingPlan>,
    pub source: Source,
    pub(super) previous: Option<Displayed>,
    pub cargo: crate::game::travel::cargo::Visit,
    /// Pins a session-owned package while any worker may open it.
    pub(super) temporary_archive: Option<Arc<crate::engine::package::archive::SessionArchive>>,
}

/// Keeps all decoded records of a pending or displayed world reusable through
/// the worker's weak identity index, including worlds too large for its LRU.
#[derive(Clone)]
pub struct PreparedLease {
    records: Arc<PreparedRecords>,
    visit_bytes: usize,
    visibility: Option<crate::engine::render::VisibilitySource>,
    transport: Option<std::sync::Weak<crate::engine::lighting::transport::TransportScene>>,
}

pub(super) struct Displayed {
    level: std::sync::Weak<LoadedLevel>,
    scene: crate::engine::render::VisibilitySource,
}

impl PreparedLease {
    pub(super) fn reusable(&self, level: &Arc<LoadedLevel>, request: &Source) -> Option<Displayed> {
        if level.level.id != request.level_id()
            || matches!(request, Source::Retained(source, _) if !Arc::ptr_eq(level, source))
        {
            return None;
        }
        Some(Displayed {
            level: Arc::downgrade(level),
            scene: self.visibility.clone()?,
        })
    }

    pub fn lifetime_probe(&self) -> LifetimeProbe {
        LifetimeProbe {
            records: Arc::downgrade(&self.records),
            build: Arc::downgrade(&self.records.build),
            transport: self.transport.clone(),
        }
    }

    /// CPU bytes retained by the active prepared records, including lazy diagnostics.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.records
            .retained_bytes()
            .saturating_add(self.visit_bytes)
    }

    pub fn image_breakdown(&self, loaded: &LoadedLevel) -> serde_json::Value {
        let mut unique = std::collections::HashSet::new();
        let mut bytes = 0_usize;
        for image in loaded
            .materials
            .textures()
            .iter()
            .map(|texture| &texture.image)
            .chain(loaded.light_sheets.iter().map(|sheet| &sheet.image))
        {
            if unique.insert(Arc::as_ptr(image)) {
                bytes = bytes.saturating_add(image.rgba.capacity());
            }
        }
        let loaded_bytes = bytes;
        for image in self
            .records
            .build
            .batches
            .iter()
            .flat_map(|batch| &batch.textures)
        {
            if unique.insert(Arc::as_ptr(image)) {
                bytes = bytes.saturating_add(image.rgba.capacity());
            }
        }
        serde_json::json!({"material_fixture_bytes":loaded_bytes,"material_fixture_prop_unique_bytes":bytes,"unique_images":unique.len(),"additional_bytes_beyond_loaded_materials":bytes.saturating_sub(loaded_bytes),"scope":"Unique source RGBA allocations across the loaded material table, fixture sheets and the prop batches. Model caches/other owners may share these same images; do not add their image counters again. GPU fitted mip chains are separate."})
    }

    pub fn memory_breakdown(&self) -> serde_json::Value {
        serde_json::json!({"build":self.records.build.memory_breakdown(),"visit_metadata_bytes":self.visit_bytes,"light_owner_bytes":self.records.owners.light_bytes(),"actor_owner_bytes":self.records.owners.actor_bytes(),"collision_record_bytes":self.records.collision.retained_heap_bytes(),"navigation_bytes":self.records.navigation.retained_heap_bytes()})
    }
}

/// Weak evidence only: never keeps an inactive map alive.
#[derive(Clone)]
pub struct LifetimeProbe {
    records: std::sync::Weak<PreparedRecords>,
    build: std::sync::Weak<LevelBuild>,
    transport: Option<std::sync::Weak<crate::engine::lighting::transport::TransportScene>>,
}
impl LifetimeProbe {
    pub fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({"prepared_record_owners":self.records.strong_count(), "prepared_build_owners":self.build.strong_count(), "transport_owners":self.transport.as_ref().map_or(0,std::sync::Weak::strong_count)})
    }
}

/// One internally compatible decoded world. The caller installs this only while
/// its generation is current.
pub struct PreparedWorld {
    pub(super) playback: Option<Box<super::audio_runtime::Playback>>,
    pub cargo: crate::game::travel::cargo::Ledger,
    pub geometry: crate::engine::render::PreparedGeometry,
    pub caustics: Option<crate::engine::render::PreparedCaustics>,
    pub transport: Option<Arc<crate::engine::lighting::transport::TransportScene>>,
    pub preparation_millis: f64,
    pub cache_hit: bool,
    pub loaded: LoadedLevel,
    pub canonical: Option<PathBuf>,
    pub revision: PackageRevision,
    pub build: Arc<LevelBuild>,
    pub collision: crate::game::session::PreparedCollision,
    pub physical: Option<super::item_runtime::PreparedItems>,
    pub characters: CharacterScene,
    pub assets: PropAssets,
    pub lease: PreparedLease,
}

#[derive(Clone)]
pub(super) struct Control {
    id: u64,
    trace: Option<LoadTrace>,
    cancelled: Arc<AtomicBool>,
    phase: Arc<AtomicU8>,
    budget: Arc<crate::engine::resources::DecodeBudget>,
    created: std::time::Instant,
    cancelled_micros: Arc<std::sync::atomic::AtomicU64>,
}
impl Control {
    pub(super) fn enter_budget(&self) -> crate::engine::resources::DecodeScope {
        crate::engine::resources::enter(Some(Arc::clone(&self.budget)))
    }

    fn mark(&self, event: &str) {
        if let Some(trace) = &self.trace {
            trace.mark(event, self.id);
        }
    }

    fn new(id: u64, trace: Option<LoadTrace>) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        Self {
            id,
            trace,
            // Worker supersession and stopping a sibling after a decode
            // failure are different. Only the former suppresses publication
            // of an error to the owner.
            budget: crate::engine::resources::DecodeBudget::new(Arc::new(AtomicBool::new(false))),
            created: std::time::Instant::now(),
            cancelled_micros: Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX)),
            cancelled,
            phase: Arc::new(AtomicU8::new(Phase::Queued.as_byte())),
        }
    }
    fn checkpoint(&self, phase: Phase) -> bool {
        if self.cancelled.load(Ordering::Relaxed) {
            return false;
        }
        self.phase.store(phase.as_byte(), Ordering::Relaxed);
        true
    }
    fn cancel(&self) {
        let elapsed = u64::try_from(self.created.elapsed().as_micros()).unwrap_or(u64::MAX);
        let _first_cancellation = self.cancelled_micros.compare_exchange(
            u64::MAX,
            elapsed,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        self.cancelled.store(true, Ordering::Relaxed);
        self.budget.cancelled.store(true, Ordering::Release);
    }
}

struct Job<I> {
    id: u64,
    input: I,
    control: Control,
}
struct Finished<O> {
    id: u64,
    outcome: Result<Option<O>, String>,
}

enum Message<I, O> {
    Prepare(Job<I>),
    Retire(O),
}

/// Shared scheduling and cancellation for map preparation and imports.
pub(super) struct Worker<I, O> {
    sender: Option<mpsc::SyncSender<Message<I, O>>>,
    receiver: Option<mpsc::Receiver<Finished<O>>>,
    handle: Option<JoinHandle<()>>,
    current: u64,
    pending: Option<Job<I>>,
    running: Option<(u64, Control)>,
}
impl<I: Send + 'static, O: Send + 'static> Worker<I, O> {
    pub(super) fn spawn(
        mut work: impl FnMut(I, &Control) -> Result<Option<O>, String> + Send + 'static,
    ) -> Result<Self, String> {
        let (sender, requests) = mpsc::sync_channel::<Message<I, O>>(1);
        let (results, receiver) = mpsc::sync_channel(1);
        let handle = std::thread::Builder::new()
            .name("places-prepare".to_string())
            .spawn(move || {
                while let Ok(message) = requests.recv() {
                    let job = match message {
                        Message::Prepare(job) => job,
                        Message::Retire(value) => {
                            drop(value);
                            continue;
                        }
                    };
                    // The callback processes cache retirement before checking
                    // cancellation. Even an already canceled job must reach it:
                    // the replacement request may itself have been canceled.
                    job.control.mark("worker_start");
                    let task = crate::engine::perf::workload::span("prepare", 1);
                    let outcome = work(job.input, &job.control);
                    drop(task);
                    job.control.mark("worker_finish");
                    crate::engine::perf::workload::report("loader", job.id);
                    // At most one request is dispatched until its result is received.
                    // Closing the result receiver releases this send during shutdown.
                    if results
                        .send(Finished {
                            id: job.id,
                            outcome,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|error| format!("Could not start level preparation: {error}"))?;
        Ok(Self {
            sender: Some(sender),
            receiver: Some(receiver),
            handle: Some(handle),
            current: 0,
            pending: None,
            running: None,
        })
    }

    pub(super) fn request(&mut self, input: I) -> Result<u64, String> {
        self.submit(input, None)
    }

    fn submit(&mut self, input: I, trace: Option<LoadTrace>) -> Result<u64, String> {
        if self.sender.is_none() {
            return Err("Level preparation is shutting down".to_string());
        }
        let next = self
            .current
            .checked_add(1)
            .ok_or_else(|| "Level request counter exhausted".to_string())?;
        self.cancel();
        self.current = next;
        let control = Control::new(next, trace);
        control.mark("enqueue");
        self.pending = Some(Job {
            id: next,
            input,
            control,
        });
        self.dispatch()?;
        Ok(next)
    }

    pub(super) fn cancel(&mut self) {
        self.pending = None;
        if let Some((_, control)) = &self.running {
            control.cancel();
        }
    }

    fn dispatch(&mut self) -> Result<(), String> {
        if self.running.is_some() {
            return Ok(());
        }
        let Some(job) = self.pending.take() else {
            return Ok(());
        };
        let running = (job.id, job.control.clone());
        let Some(sender) = self.sender.as_ref() else {
            return Ok(());
        };
        match sender.try_send(Message::Prepare(job)) {
            Ok(()) => self.running = Some(running),
            Err(mpsc::TrySendError::Full(Message::Prepare(pending_job))) => {
                self.pending = Some(pending_job);
            }
            Err(mpsc::TrySendError::Full(Message::Retire(_))) => {
                return Err("Unexpected retirement message during dispatch".to_string());
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                return Err("Level preparation worker stopped".to_string());
            }
        }
        Ok(())
    }

    pub(super) fn poll(&mut self) -> Option<(u64, Result<O, String>)> {
        let received = self.receiver.as_ref()?.try_recv();
        match received {
            Ok(done) => {
                let accepted = self.running.as_ref().is_some_and(|(id, control)| {
                    *id == done.id
                        && done.id == self.current
                        && !control.cancelled.load(Ordering::Relaxed)
                });
                self.running = None;
                if !accepted {
                    if let Ok(Some(value)) = done.outcome
                        && let Some(sender) = &self.sender
                    {
                        // No next preparation is dispatched before this result is
                        // consumed, so the bounded request slot is available.
                        if let Err(error) = sender.try_send(Message::Retire(value)) {
                            // Retiring a cancelled result is best effort during
                            // shutdown; a failed send owns and drops the value.
                            crate::engine::logging::warn(format!(
                                "[loading] could not retire cancelled preparation: {error}"
                            ));
                        }
                    }
                    if let Err(error) = self.dispatch() {
                        return Some((self.current, Err(error)));
                    }
                    return None;
                }
                if let Err(error) = self.dispatch() {
                    return Some((self.current, Err(error)));
                }
                match done.outcome {
                    Ok(Some(value)) => Some((done.id, Ok(value))),
                    Ok(None) => None,
                    Err(error) => Some((done.id, Err(error))),
                }
            }
            Err(mpsc::TryRecvError::Empty) => self
                .dispatch()
                .err()
                .map(|error| (self.current, Err(error))),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                let (id, control) = self.running.take()?;
                (!control.cancelled.load(Ordering::Relaxed)).then(|| {
                    (
                        id,
                        Err("Level preparation worker stopped before completing".to_string()),
                    )
                })
            }
        }
    }

    fn phase(&self) -> Option<Phase> {
        if self.pending.is_some() {
            return Some(Phase::Queued);
        }
        self.running.as_ref().and_then(|(_, control)| {
            (!control.cancelled.load(Ordering::Relaxed))
                .then(|| Phase::from_byte(control.phase.load(Ordering::Relaxed)))
        })
    }
}
impl<I, O> Worker<I, O> {
    pub(super) fn shutdown(&mut self) {
        self.pending = None;
        if let Some((_, control)) = &self.running {
            control.cancel();
        }
        self.sender = None;
        self.receiver = None;
    }
    pub(super) fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub(super) fn join_finished(&mut self) -> Result<bool, String> {
        if !self.is_finished() {
            return Ok(false);
        }
        if let Some(handle) = self.handle.take() {
            handle.join().map_err(|payload| {
                format!(
                    "Level preparation worker panicked: {}",
                    crate::engine::logging::panic_message(payload.as_ref())
                )
            })?;
        }
        Ok(true)
    }
}
impl<I, O> Drop for Worker<I, O> {
    fn drop(&mut self) {
        // Normal shutdown keeps pumping until is_finished and calls join_finished.
        // Unwinding still closes channels and cancels, never blocks the UI in Drop.
        self.shutdown();
        if let Err(error) = self.join_finished() {
            crate::engine::logging::warn(format!("[loading] shutdown: {error}"));
        }
    }
}

/// The snapshot against which all prepared records were decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PackageKey {
    revision: PackageRevision,
}

impl PackageKey {
    fn check_loaded(&self, loaded: &LoadedLevel) -> Result<(), String> {
        if loaded.package_identity.as_deref() != Some(self.revision.manifest_sha256()) {
            return Err(
                "Map package changed since its level was read; reload the map before changing settings"
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// One decoded world retained by the worker cache.
struct PreparedRecords {
    owners: VisitOwners,
    build: Arc<LevelBuild>,
    collision: CompiledCollision,
    /// Validated immutable navigation and region statistics, shared by installs.
    navigation: crate::engine::nav::NavMesh,
}

impl PreparedRecords {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(2))
            .saturating_add(self.owners.retained_bytes())
            .saturating_add(self.build.retained_bytes())
            .saturating_add(self.collision.retained_heap_bytes())
            .saturating_add(self.navigation.retained_heap_bytes())
    }
}

/// Small worker-owned LRU. Eviction releases only the cache's Arc; a displayed
/// world remains valid. Oversized worlds are prepared normally but not retained.
#[derive(Default)]
struct BuildCache {
    entries: std::collections::VecDeque<(PackageKey, Arc<PreparedRecords>, usize)>,
    limits: Option<(usize, usize)>,
}
impl BuildCache {
    fn refresh_charges(&mut self) {
        for (key, records, bytes) in &mut self.entries {
            *bytes = records
                .retained_bytes()
                .saturating_add(key.revision.retained_bytes());
        }
    }

    fn enforce_limits(&mut self) {
        self.refresh_charges();
        if let Some((max_entries, max_bytes)) = self.limits {
            while self.entries.len() > max_entries
                || self
                    .entries
                    .iter()
                    .fold(0_usize, |total, (_, _, bytes)| total.saturating_add(*bytes))
                    > max_bytes
            {
                drop(self.entries.pop_front());
            }
        }
    }

    fn get(&mut self, key: &PackageKey) -> Option<Arc<PreparedRecords>> {
        self.enforce_limits();
        let position = self
            .entries
            .iter()
            .position(|(stored, _, _)| stored.revision.allows_reuse(&key.revision))?;
        let entry = self.entries.remove(position)?;
        let records = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(records)
    }

    fn insert(&mut self, key: PackageKey, records: Arc<PreparedRecords>) {
        if cfg!(unix) {
            self.insert_with_limits(key, records, 3, 192 * 1024 * 1024);
        }
    }

    fn insert_with_limits(
        &mut self,
        key: PackageKey,
        records: Arc<PreparedRecords>,
        max_entries: usize,
        max_bytes: usize,
    ) {
        self.limits = Some((max_entries, max_bytes));
        self.enforce_limits();
        let bytes = records
            .retained_bytes()
            .saturating_add(key.revision.retained_bytes());
        if max_entries == 0 || bytes > max_bytes {
            return;
        }
        while self.entries.len() >= max_entries
            || self
                .entries
                .iter()
                .fold(bytes, |total, (_, _, size)| total.saturating_add(*size))
                > max_bytes
        {
            drop(self.entries.pop_front());
        }
        self.entries.push_back((key, records, bytes));
    }
}

fn test_delay() -> Result<u64, String> {
    let delay = if std::env::var("PLACES_BENCH").as_deref() == Ok("1") {
        std::env::var("PLACES_PREPARE_DELAY_MS")
            .ok()
            .map(|value| value.parse::<u64>())
            .transpose()
            .map_err(|error| error.to_string())?
            .unwrap_or(0)
            .min(60_000)
    } else {
        0
    };
    Ok(delay)
}

pub(super) enum Preparation {
    World(Box<PreparedWorld>),
    Offer(Box<super::checkpoints::Offer>),
}

pub struct Loader {
    worker: Worker<Option<Request>, Preparation>,
    release_requested: Arc<AtomicBool>,
}

fn remember_build(
    identities: &mut std::collections::VecDeque<(PackageKey, std::sync::Weak<PreparedRecords>)>,
    key: PackageKey,
    records: &Arc<PreparedRecords>,
) {
    // Weak identities keep an oversized displayed world reusable after a
    // different preparation is cancelled, without retaining its geometry.
    identities.retain(|(previous, cached_records)| {
        previous != &key && cached_records.strong_count() != 0
    });
    while identities.len() >= 8 {
        drop(identities.pop_front());
    }
    identities.push_back((key, Arc::downgrade(records)));
}

/// The prepared records a previous preparation of `key` can satisfy, if any.
///
/// Weak identities keep an oversized displayed world reusable after a
/// different preparation is cancelled, without retaining its geometry.
fn reusable_records(
    key: &PackageKey,
    builds: &mut BuildCache,
    identities: &mut std::collections::VecDeque<(PackageKey, std::sync::Weak<PreparedRecords>)>,
) -> Option<Arc<PreparedRecords>> {
    identities.retain(|(_, records)| records.strong_count() != 0);
    builds
        .entries
        .retain(|(previous, _, _)| previous.revision.retain_alongside(&key.revision));
    builds.get(key).or_else(|| {
        identities.iter().find_map(|(previous, records)| {
            previous
                .revision
                .allows_reuse(&key.revision)
                .then(|| records.upgrade())
                .flatten()
        })
    })
}

/// Propagates a worker-panic join failure as an ordinary preparation error.
fn joined_world(
    joined: std::thread::Result<Result<crate::engine::package::world::WorldRecords, String>>,
) -> Result<crate::engine::package::world::WorldRecords, String> {
    joined.map_err(|payload| {
        format!(
            "level preparation worker panicked: {}",
            crate::engine::logging::panic_message(payload.as_ref())
        )
    })?
}

/// Decodes one request into an installable world, reusing the worker cache.
#[expect(
    clippy::too_many_lines,
    reason = "one cohesive decode-to-world pipeline"
)] // one cohesive decode-to-world pipeline
fn prepare_world(
    manager: &mut LevelManager,
    request: Request,
    control: &Control,
    assets: &mut PropAssets,
    builds: &mut BuildCache,
    identities: &mut std::collections::VecDeque<(PackageKey, std::sync::Weak<PreparedRecords>)>,
    delay: u64,
) -> Result<Option<Preparation>, String> {
    // The request's readers and scoped decode threads finish before this drops.
    let _temporary_archive = request.temporary_archive;
    let mut recordings = request.recordings;
    let _decode_scope = crate::engine::resources::enter(Some(Arc::clone(&control.budget)));
    let started = std::time::Instant::now();
    // Retire optional prior owners before admitting new allocations. Displayed
    // and pending worlds own independent Arcs and remain available for rollback.
    builds.enforce_limits();
    if !control.checkpoint(Phase::Reading) {
        return Ok(None);
    }
    let delay_started = std::time::Instant::now();
    while delay_started.elapsed() < std::time::Duration::from_millis(delay) {
        if control.cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // An installable entry's world cache key is known before the read, so a
    // repeated load can skip the compiled-world read entirely.
    let mut planned: Option<(PackageKey, Option<Arc<PreparedRecords>>)> = None;
    // The world records, already read while the level's own assets resolved.
    let mut prefetched_world: Option<crate::engine::package::world::WorldRecords> = None;
    let fresh_entry = matches!(&request.source, Source::Entry(_, _));
    let mut installation = None;
    let mut dependencies = None;
    let mut posed = None;
    let mut loaded = match request.source {
        Source::Entry(mut entry, identity) => {
            let canonical =
                std::fs::canonicalize(&entry.path).map_err(|problem| problem.to_string())?;
            if identity
                .exact_path
                .as_ref()
                .is_some_and(|expected| *expected != canonical)
            {
                return Err(
                    "Checkpoint installation changed before preparation; select the level again"
                        .into(),
                );
            }
            let original = std::mem::replace(&mut entry.path, canonical.clone());
            let mut offer = None;
            let mut reusable = None;
            control.mark("admission_begin");
            let (inputs, actors, resolved) = PlayInputs::read(
                &entry,
                assets,
                recordings.as_mut(),
                |inputs, reader, models| {
                    control.mark("admission_end");
                    identity.check_revision(inputs.revision())?;
                    if identity.probe_checkpoint && inputs.opened().level.saving {
                        let mut selected = entry.clone();
                        selected.path.clone_from(&original);
                        offer =
                            super::checkpoints::Offer::probe(selected, canonical.clone(), inputs)?;
                        if offer.is_some() {
                            return Ok(None);
                        }
                    }
                    crate::engine::resources::checkpoint()?;
                    let key = PackageKey {
                        revision: inputs.revision().clone(),
                    };
                    reusable = reusable_records(&key, builds, identities);
                    if reusable.is_some() {
                        inputs.prepare_dynamic_models(models)?;
                        control.mark("pixels_begin");
                        let result = manager.resolve_opened_level(&entry, inputs).map(Some);
                        control.mark("pixels_end");
                        return result;
                    }
                    // The archive remains selected for this exact member until
                    // both branches have joined and the named file is rechecked.
                    let failure = std::sync::OnceLock::new();
                    let stop_sibling = |message: &String| {
                        if failure.set(message.clone()).is_ok() {
                            control.budget.cancelled.store(true, Ordering::Release);
                        }
                    };
                    let (resolution, world) = std::thread::scope(|scope| {
                        let budget = crate::engine::resources::current();
                        let records = scope.spawn(|| {
                            let _world_scope = crate::engine::resources::enter(budget);
                            control.mark("records_begin");
                            let branch = crate::engine::perf::workload::span("records", 1);
                            let result = reader.load(models).inspect_err(stop_sibling);
                            drop(branch);
                            control.mark("records_end");
                            crate::engine::perf::workload::report("records", control.id);
                            result
                        });
                        control.mark("pixels_begin");
                        let pixels = manager
                            .resolve_opened_level(&entry, inputs)
                            .inspect_err(stop_sibling);
                        control.mark("pixels_end");
                        (pixels, records.join())
                    });
                    control.mark("joined");
                    if let Some(reason) = failure.into_inner() {
                        return Err(reason);
                    }
                    let pixels = resolution?;
                    prefetched_world = Some(joined_world(world)?);
                    Ok(Some(pixels))
                },
            )?;
            if let Some(prompt) = offer {
                return Ok(Some(Preparation::Offer(Box::new(prompt))));
            }
            let pixels = resolved.ok_or("Missing level material resolution")?;
            posed = Some(actors);
            let (revision, opened, checked) = inputs.into_parts();
            dependencies = Some(checked);
            let loaded = pixels.assemble(entry, opened, revision.manifest_sha256().to_owned());
            installation = Some((original, canonical));
            planned = Some((PackageKey { revision }, reusable));
            loaded
        }
        Source::Retained(loaded, _) => Arc::unwrap_or_clone(loaded),
    };
    // The injected delay runs on both sides of the read so a test script can
    // coordinate an in-place package edit *after* the worker has read the
    // original bytes; that is the in-flight content-change race the request
    // identity guards. The delay is inert unless PLACES_BENCH=1. The Geometry
    // checkpoint is published between the two halves, so the trace's phase
    // mark is what proves the bytes were consumed.
    if !control.checkpoint(Phase::Geometry) {
        return Ok(None);
    }
    let geometry_delay_started = std::time::Instant::now();
    while geometry_delay_started.elapsed() < std::time::Duration::from_millis(delay) {
        if control.cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let (key, reusable) = if let Some(planned_build) = planned {
        planned_build
    } else {
        let (revision, manifest) = PackageRevision::inspect_entry(&loaded.entry)?;
        let key = PackageKey { revision };
        let reusable = reusable_records(&key, builds, identities);
        if reusable.is_some() {
            dependencies = Some(PlayInputs::check_retained(
                &manifest,
                &loaded.level,
                recordings.as_mut(),
            )?);
            assets.synchronize_dependencies(&manifest.dependencies);
            assets.prepare_spawn_templates(&loaded.level, loaded.catalog.assets(), |_| None)?;
        }
        (key, reusable)
    };
    // Semantics, prepared records and the cache key must describe the same
    // manifest, including retained worlds used for graphics-only changes.
    key.check_loaded(&loaded)?;
    crate::engine::logging::info(format_args!(
        "[loading] package identity level={} sha256={} source={}",
        loaded.level.id,
        key.revision.manifest_sha256(),
        loaded.entry.path.display()
    ));
    // World decoding synchronizes model ownership on cache misses. Hits also
    // release unrelated models and retain only this request's dependency hashes.
    key.revision.check_named_file(&loaded.entry.path)?;
    let cache_hit = reusable.is_some();
    let records = if let Some(records) = reusable {
        crate::engine::logging::info(format_args!(
            "[loading] compiled-cache hit level={}",
            loaded.level.id,
        ));
        records
    } else {
        crate::engine::logging::info(format_args!(
            "[loading] compiled-cache miss level={}",
            loaded.level.id,
        ));
        // A retained definition can already be missing passengers. On a
        // miss, capture the owners from the same checked input as the world.
        let (world, owners) = match prefetched_world {
            Some(world) => (world, VisitOwners::capture(&loaded.level, &loaded.catalog)?),
            None => load_entry_world(
                &loaded.entry,
                &key,
                assets,
                &loaded.catalog,
                recordings.as_mut(),
                &mut dependencies,
            )?,
        };
        let build = Arc::new(LevelBuild {
            mesh: Arc::new(world.mesh),
            batches: world.props,
            placement: world
                .placement
                .ok_or("Missing compiled world fixture placement")?,
            timings: crate::engine::render::BuildTimings::default(),
        });
        let records = Arc::new(PreparedRecords {
            owners,
            build,
            collision: world.collision,
            navigation: crate::engine::nav::NavMesh::from_validated(world.navigation),
        });
        if control.cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        builds.insert(key.clone(), Arc::clone(&records));
        records
    };
    remember_build(identities, key.clone(), &records);
    if !control.checkpoint(Phase::Collision) {
        return Ok(None);
    }
    // A malformed navigation record fails the load: there is no runtime
    // bake or repair path, and a world without navigation would silently
    // disable every AI behavior.
    let cargo = if fresh_entry {
        request.cargo.apply(&mut loaded.level, &loaded.catalog)?
    } else {
        request.cargo.refresh(&mut loaded.level, &loaded.catalog)?
    };
    // Records include immutable geometry, owner order, water and lights.
    // Reuse them only for the same Unix revision and an unmodified visit
    // on both sides. Never seed a new lease from a retained cargo layout.
    let previous = request
        .previous
        .filter(|old| !cargo.has_travellers() && old.scene.matches(&records.build));
    let original_layout = !cargo.has_travellers() && (fresh_entry || previous.is_some());
    if original_layout {
        crate::engine::loader::validate_admitted_visit(&loaded.level, &records.collision)?;
    } else {
        crate::engine::loader::validate_installed_level(&loaded.level, &records.collision)?;
    }
    let build = records
        .owners
        .visit_build(&loaded.level, &loaded.catalog, &records.build)?;
    let visit_bytes = if Arc::ptr_eq(&build, &records.build) {
        0
    } else {
        build.metadata_bytes()
    };
    let navigation = records.navigation.clone();
    let actors = match posed.filter(|_| original_layout) {
        Some(checked) => checked,
        None => {
            crate::engine::entities::PosedActors::prepare(&loaded.level, &loaded.catalog, assets)?
        }
    };
    let collision = CollisionWorld::from_compiled_playable(
        &loaded,
        records.collision.clone(),
        navigation,
        actors,
    )?
    .with_ground_materials(&loaded.level, &loaded.materials);
    collision.world.validate_guest_capability()?;
    let mut physical_timer = crate::engine::perf::loading::StageTimer::new("prepare");
    let physical = if fresh_entry {
        let mut items = super::item_runtime::PreparedItems::prepare(&loaded, &collision, assets)?;
        cargo.restore_npc_residents(
            &loaded.level.id,
            key.revision.manifest_sha256(),
            &mut items,
        )?;
        Some(items)
    } else {
        None
    };
    physical_timer.step("physical-items");
    let indexed = if recordings.is_some() {
        crate::game::session::PreparedCollision::new(collision)
    } else {
        // A pure graphics refresh never replaces live gameplay queries.
        crate::game::session::PreparedCollision::default()
    };
    let playback = recordings
        .map(|plan| super::audio_runtime::Playback::prepare(&loaded, plan))
        .transpose()?;
    physical_timer.step("audio");
    if !control.checkpoint(Phase::Characters) {
        return Ok(None);
    }
    loaded.prop_hunt = crate::engine::prop_hunt::Forms::load(
        &loaded.level,
        &loaded.catalog,
        assets,
        &loaded.materials,
    )?;
    if let Some(forms) = &loaded.prop_hunt {
        forms.validate_routes(&loaded.level, &records.collision, &records.navigation)?;
    }
    if crate::engine::level::zombie_horde::enabled(&loaded.level) {
        crate::engine::level::zombie_horde::validate_zombie_assets(
            &loaded.level,
            loaded.catalog.assets(),
            assets,
        )?;
    }
    let characters =
        CharacterScene::spawn_characters(&loaded.level, loaded.catalog.as_ref(), assets);
    crate::engine::game_mode::validate_hunt_seats(&loaded.level, characters.characters().len())?;
    crate::game::zombie_horde::validate_character_capacity(
        &loaded.level,
        characters.characters().len(),
    )?;
    for (prop, id) in loaded
        .level
        .props
        .iter()
        .zip(loaded.level.prop_instance_ids())
    {
        if (prop.tall_guest.is_some() || prop.feltling.is_some())
            && characters.character(&id).is_none()
        {
            return Err(format!(
                "{id}: creature has no native character render owner"
            ));
        }
    }
    if !control.checkpoint(Phase::Visibility) {
        return Ok(None);
    }
    let mut timer = crate::engine::perf::loading::StageTimer::new("prepare");
    let canonical_build = original_layout && Arc::ptr_eq(&build, &records.build);
    let displayed = previous
        .as_ref()
        .filter(|_| canonical_build)
        .and_then(|old| Some((&old.scene, old.level.upgrade()?)));
    let geometry = crate::engine::render::PreparedGeometry::from_compiled(
        &loaded,
        &build,
        &records.collision.water,
        displayed
            .as_ref()
            .map(|(scene, level)| (*scene, level.as_ref())),
        assets,
    )?;
    let visibility = canonical_build.then(|| geometry.source(&build));
    let transport = Some(Arc::clone(&geometry.transport));
    timer.step("world-pack-occlusion");
    let caustics = crate::engine::render::PreparedCaustics::prepare(&loaded.level);
    timer.step("caustics");
    crate::engine::resources::checkpoint()?;
    if let Some(checked) = dependencies {
        checked.check()?;
    }
    key.revision.check_named_file(&loaded.entry.path)?;
    let _ready_admission = crate::engine::resources::allocation(0)?;
    if !control.checkpoint(Phase::Ready) {
        return Ok(None);
    }
    let transport_probe = transport.as_ref().map(Arc::downgrade);
    let canonical = installation.map(|(original, canonical)| {
        // Keep discovery's original alias for later UI/legacy compatibility,
        // while carrying the actual prepared path separately to the app.
        loaded.entry.path = original;
        canonical
    });
    Ok(Some(Preparation::World(Box::new(PreparedWorld {
        playback,
        cargo,
        geometry,
        caustics,
        transport,
        preparation_millis: started.elapsed().as_secs_f64() * 1000.0,
        cache_hit,
        loaded,
        canonical,
        revision: key.revision,
        build,
        collision: indexed,
        physical,
        characters,
        assets: assets.clone(),
        lease: PreparedLease {
            records,
            visit_bytes,
            visibility,
            transport: transport_probe,
        },
    }))))
}

fn clear_retained(
    manager: &LevelManager,
    assets: &mut PropAssets,
    builds: &mut BuildCache,
    identities: &mut std::collections::VecDeque<(PackageKey, std::sync::Weak<PreparedRecords>)>,
) {
    let retired_bytes = builds
        .entries
        .iter()
        .fold(0_usize, |bytes, (_, _, charge)| {
            bytes.saturating_add(*charge)
        });
    builds.entries.clear();
    // These identities own nothing. Keep the displayed/rollback world's weak
    // lookup usable when a completed CPU preparation is canceled during upload.
    identities.retain(|(_, records)| records.strong_count() != 0);
    manager.release_cached_images();
    *assets = PropAssets::load_default();
    crate::engine::logging::info(format!(
        "[map-lifetime] worker caches released: prepared=0 retired_bytes={retired_bytes} weak_identities={} images=0 models=0",
        identities.len()
    ));
}

impl Loader {
    /// Transfers the existing manager (including decoded images) to one persistent worker.
    pub fn new(
        initialize: impl FnOnce() -> Result<LevelManager, String> + Send + 'static,
    ) -> Result<Self, String> {
        let mut initializer = Some(initialize);
        let mut prepared_manager = None;
        let delay = test_delay()?;
        let mut assets = PropAssets::load_default();
        let mut builds = BuildCache::default();
        // The renderer owns the active world even when it is too large for the
        // LRU. A weak reference permits texture-only refits without retaining
        // another oversized world after it is no longer displayed.
        let mut identities: std::collections::VecDeque<(
            PackageKey,
            std::sync::Weak<PreparedRecords>,
        )> = std::collections::VecDeque::new();
        let release_requested = Arc::new(AtomicBool::new(false));
        let release_worker = Arc::clone(&release_requested);
        let mut worker = Worker::spawn(move |request: Option<Request>, control| {
            if prepared_manager.is_none() {
                let prepare = initializer
                    .take()
                    .ok_or("Level preparation initialization already failed")?;
                prepared_manager = Some(prepare()?);
            }
            let manager = prepared_manager
                .as_mut()
                .ok_or("Missing prepared level manager")?;
            #[cfg(feature = "visual-diagnostics")]
            if std::env::var_os("PLACES_LOAD_TRACE").is_some() {
                crate::engine::logging::info(format!(
                    "[memory-stage] worker-images {}",
                    manager.diagnostic_cached_images()
                ));
            }
            if release_worker.swap(false, Ordering::AcqRel) {
                clear_retained(manager, &mut assets, &mut builds, &mut identities);
            }
            let Some(input) = request else {
                return Ok(None);
            };
            if crate::engine::resources::process_memory_bytes().is_some_and(|bytes| {
                bytes > crate::engine::resources::cpu_budget().saturating_mul(3) / 4
            }) {
                builds.entries.clear();
                manager.release_cached_images();
            }
            let outcome = prepare_world(
                manager,
                input,
                control,
                &mut assets,
                &mut builds,
                &mut identities,
                delay,
            );
            if control.cancelled.load(Ordering::Relaxed) || outcome.is_err() {
                builds.entries.clear();
                manager.release_cached_images();
                assets = PropAssets::load_default();
                identities.retain(|(_, records)| records.strong_count() != 0);
                if control.cancelled.load(Ordering::Relaxed)
                    && std::env::var_os("PLACES_LOAD_TRACE").is_some()
                {
                    let elapsed =
                        u64::try_from(control.created.elapsed().as_micros()).unwrap_or(u64::MAX);
                    let retirement_micros =
                        elapsed.saturating_sub(control.cancelled_micros.load(Ordering::Relaxed));
                    crate::engine::logging::info(format!(
                        "[loading-cancel] worker_retired_us={retirement_micros} decoded_bytes={}",
                        control.budget.decoded.load(Ordering::Relaxed)
                    ));
                }
            }
            if release_worker.swap(false, Ordering::AcqRel) {
                // A canceled decode must finish before cache retirement is acknowledged.
                clear_retained(manager, &mut assets, &mut builds, &mut identities);
                if control.cancelled.load(Ordering::Relaxed) {
                    return Ok(None);
                }
            }
            outcome
        })?;
        // One initial maintenance request performs bootstrap on this same
        // persistent worker before any world request can be dispatched.
        let _initialization = worker.request(None)?;
        Ok(Self {
            worker,
            release_requested,
        })
    }
    pub fn decoded_bytes(&self) -> u64 {
        self.worker.running.as_ref().map_or(0, |(_, control)| {
            control.budget.decoded.load(Ordering::Relaxed)
        })
    }
    pub(super) fn request(&mut self, request: Request, trace: &LoadTrace) -> Result<u64, String> {
        self.worker
            .submit(Some(request), trace.is_recording().then(|| trace.clone()))
    }

    pub(super) const fn next_generation(&self) -> u64 {
        self.worker.current.saturating_add(1)
    }
    /// Serial maintenance on the existing worker; a later request cannot lose it.
    pub fn release_retained(&mut self) -> Result<(), String> {
        self.release_requested.store(true, Ordering::Release);
        let _maintenance = self.worker.request(None)?;
        Ok(())
    }
    pub fn cancel(&mut self) {
        self.worker.cancel();
        if self.release_requested.load(Ordering::Acquire)
            && let Err(error) = self.worker.request(None)
        {
            crate::engine::logging::warn(format!(
                "[loading] could not schedule cache retirement: {error}"
            ));
        }
    }
    pub(super) fn poll(&mut self) -> Option<(u64, Result<Preparation, String>)> {
        self.worker.poll()
    }
    pub fn phase(&self) -> Option<Phase> {
        self.worker.phase()
    }
    pub fn diagnostic_work(&self) -> serde_json::Value {
        serde_json::json!({"running":self.worker.running.as_ref().map(|(id, control)| serde_json::json!({"id":id,"cancelled":control.cancelled.load(Ordering::Acquire),"phase":control.phase.load(Ordering::Acquire)})),"pending":self.worker.pending.as_ref().map(|job|job.id),"cache_release_requested":self.release_requested.load(Ordering::Acquire)})
    }
    pub fn shutdown(&mut self) {
        self.worker.shutdown();
    }
    pub fn is_finished(&self) -> bool {
        self.worker.is_finished()
    }
    pub fn join_finished(&mut self) -> Result<bool, String> {
        self.worker.join_finished()
    }
}

/// Decode the same prepared records for every graphics configuration.
fn load_entry_world(
    entry: &LevelEntry,
    key: &PackageKey,
    assets: &mut PropAssets,
    catalog: &crate::engine::loader::PropCatalog,
    recordings: Option<&mut crate::engine::audio::RecordingPlan>,
    dependencies: &mut Option<crate::engine::package::dependencies::VerifiedInputs>,
) -> Result<(crate::engine::package::world::WorldRecords, VisitOwners), String> {
    match entry.source_type {
        LevelSourceType::Bundled | LevelSourceType::Installed => {
            let (admitted, _, result) =
                PlayInputs::read(entry, assets, recordings, |inputs, reader, models| {
                    if inputs.revision() != &key.revision {
                        return Err("Map package changed during graphics preparation".into());
                    }
                    let owners = VisitOwners::capture(&inputs.opened().level, catalog)?;
                    Ok((reader.load(models)?, owners))
                })?;
            *dependencies = Some(admitted.into_parts().2);
            Ok(result)
        }
    }
}
