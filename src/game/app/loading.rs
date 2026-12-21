//! One bounded CPU worker that decodes compiled map packages; SDL and GPU
//! installation remain owned by the frame loop.
//!
//! The player performs no static preparation. A request names a package and a
//! lightmap quality; the worker resolves the level's texture *pixels* through
//! the installed content bundle and decodes the package's prepared records
//! (geometry, prop batches, baked lighting, lightmap atlas, collision, probe
//! captures) concurrently, then hands the frame loop a world it can install.
//! Geometry emission, the lighting bake, chart planning, atlas filling, probe
//! capture and static collision derivation all happen offline in
//! `places-map-compiler`.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use crate::engine::loader::{LevelEntry, LevelManager, LevelSourceType, LoadedLevel};
use crate::engine::package::collision::CompiledCollision;
use crate::engine::package::world::{PackageRevision, ProbeCaptures};
use crate::engine::props::PropAssets;
use crate::engine::quality::LightmapQuality;
use crate::engine::render::{CharacterScene, LevelBuild};
use crate::game::CollisionWorld;

#[cfg(test)]
#[path = "../tests/loader_maintenance.rs"]
mod maintenance_tests;

#[cfg(test)]
#[path = "../tests/package_preparation.rs"]
mod package_preparation;

/// Where one preparation stands, for the loading screen and the load trace.
///
/// `Reading` spans the level's own assets *and* its compiled variant: the two
/// come from different files and caches and are read concurrently, so the
/// variant's read/decode overlaps the material and texture resolution. The
/// `Geometry` boundary is published once both halves are done, before the
/// records are assembled into an installable world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    Queued = 0,
    Reading = 1,
    Geometry = 2,
    Lightmaps = 3,
    Collision = 4,
    Characters = 5,
    Visibility = 6,
    Ready = 7,
}
impl Phase {
    const fn as_byte(self) -> u8 {
        match self {
            Self::Queued => 0,
            Self::Reading => 1,
            Self::Geometry => 2,
            Self::Lightmaps => 3,
            Self::Collision => 4,
            Self::Characters => 5,
            Self::Visibility => 6,
            Self::Ready => 7,
        }
    }

    const fn from_byte(value: u8) -> Self {
        match value {
            1 => Self::Reading,
            2 => Self::Geometry,
            3 => Self::Lightmaps,
            4 => Self::Collision,
            5 => Self::Characters,
            6 => Self::Visibility,
            7 => Self::Ready,
            _ => Self::Queued,
        }
    }
}

/// Package revision captured when a request is created.
#[derive(Clone, Debug)]
pub struct SourceIdentity {
    revision: Option<PackageRevision>,
    exact_path: Option<PathBuf>,
}

impl SourceIdentity {
    fn capture(entry: &LevelEntry) -> Self {
        Self {
            revision: PackageRevision::inspect_entry(entry)
                .ok()
                .map(|(revision, _)| revision),
            exact_path: None,
        }
    }

    fn matches(&self, other: &Self) -> bool {
        self.exact_path == other.exact_path
            && self
                .revision
                .as_ref()
                .zip(other.revision.as_ref())
                .is_some_and(|(left, right)| {
                    if self.exact_path.is_some() {
                        left == right
                    } else {
                        left.allows_reuse(right)
                    }
                })
    }

    fn check_revision(&self, revision: &PackageRevision) -> Result<(), String> {
        if self.exact_path.is_some() && self.revision.as_ref() != Some(revision) {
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
    /// A world whose definition and materials must be reused (graphics-only
    /// changes, e.g. a lightmap quality switch). The package is re-read from
    /// its recorded location.
    Retained(Box<LoadedLevel>, SourceIdentity),
}
impl Source {
    /// A discovered-package request that snapshots the package identity now.
    #[must_use]
    pub fn entry(entry: LevelEntry) -> Self {
        let identity = SourceIdentity::capture(&entry);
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
    pub fn retained(loaded: LoadedLevel) -> Self {
        let identity = SourceIdentity::capture(&loaded.entry);
        Self::Retained(Box::new(loaded), identity)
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

/// One decoded package variant plus the level it belongs to.
pub struct Request {
    pub source: Source,
    pub lightmaps: LightmapQuality,
    pub cargo: super::elevator_cargo::Visit,
    /// Pins a session-owned package while any worker may open it.
    pub(super) temporary_archive: Option<Arc<crate::engine::package::archive::SessionArchive>>,
}

/// Keeps all decoded records of a pending or displayed world reusable through
/// the worker's weak identity index, including worlds too large for its LRU.
#[derive(Clone)]
pub struct PreparedLease {
    records: Arc<PreparedRecords>,
    transport: Option<std::sync::Weak<crate::engine::lighting::transport::TransportScene>>,
}

impl PreparedLease {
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
        self.records.retained_bytes()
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
            .chain(
                self.records
                    .build
                    .static_light_off
                    .iter()
                    .flat_map(|state| &state.batches),
            )
            .flat_map(|batch| &batch.textures)
        {
            if unique.insert(Arc::as_ptr(image)) {
                bytes = bytes.saturating_add(image.rgba.capacity());
            }
        }
        serde_json::json!({"material_fixture_bytes":loaded_bytes,"material_fixture_prop_unique_bytes":bytes,"unique_images":unique.len(),"additional_bytes_beyond_loaded_materials":bytes.saturating_sub(loaded_bytes),"scope":"Unique source RGBA allocations across the loaded material table, fixture sheets and both prop banks. Model caches/other owners may share these same images; do not add their image counters again. GPU fitted mip chains are separate."})
    }

    pub fn memory_breakdown(&self) -> serde_json::Value {
        serde_json::json!({"build":self.records.build.memory_breakdown(),"collision_record_bytes":self.records.collision.retained_heap_bytes(),"navigation_bytes":self.records.navigation.retained_heap_bytes()})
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
    pub cargo: super::elevator_cargo::Ledger,
    pub geometry: crate::engine::render::PreparedGeometry,
    pub caustics: Option<crate::engine::render::PreparedCaustics>,
    pub transport: Option<Arc<crate::engine::lighting::transport::TransportScene>>,
    pub preparation_millis: f64,
    pub cache_hit: bool,
    pub loaded: LoadedLevel,
    pub canonical: Option<PathBuf>,
    pub revision: PackageRevision,
    pub build: Arc<LevelBuild>,
    pub collision: CollisionWorld,
    pub physical: Option<super::item_runtime::PreparedItems>,
    pub characters: CharacterScene,
    pub assets: PropAssets,
    pub lightmaps: LightmapQuality,
    pub probes: ProbeCaptures,
    pub lease: PreparedLease,
}

#[derive(Clone)]
pub(super) struct Control {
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

    fn new() -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        Self {
            budget: crate::engine::resources::DecodeBudget::new(Arc::clone(&cancelled)),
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

/// Scheduling stays generic so cancellation tests never need a renderer, assets, or real bake.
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
                    let outcome = work(job.input, &job.control);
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
        if self.sender.is_none() {
            return Err("Level preparation is shutting down".to_string());
        }
        let next = self
            .current
            .checked_add(1)
            .ok_or_else(|| "Level request counter exhausted".to_string())?;
        self.cancel();
        self.current = next;
        self.pending = Some(Job {
            id: next,
            input,
            control: Control::new(),
        });
        self.dispatch()?;
        Ok(next)
    }

    fn cancel(&mut self) {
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

/// One file revision and quality whose prepared records were decoded together.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PackageKey {
    revision: PackageRevision,
    quality: LightmapQuality,
}

impl PackageKey {
    fn for_entry(entry: &LevelEntry, quality: LightmapQuality) -> Result<Self, String> {
        let (revision, _) = PackageRevision::inspect_entry(entry)?;
        Ok(Self { revision, quality })
    }

    fn check_loaded(&self, loaded: &LoadedLevel) -> Result<(), String> {
        if loaded.package_identity.as_deref() != Some(self.revision.manifest_sha256()) {
            return Err(
                "Map package changed since its level was read; reload the map before changing lighting"
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// One decoded package variant retained by the worker cache.
struct PreparedRecords {
    build: Arc<LevelBuild>,
    collision: CompiledCollision,
    /// Validated immutable navigation and region statistics, shared by installs.
    navigation: crate::engine::nav::NavMesh,
    probes: ProbeCaptures,
}

impl PreparedRecords {
    fn retained_bytes(&self) -> usize {
        let probe_bytes = [&self.probes.medium, &self.probes.full]
            .into_iter()
            .flatten()
            .map(|capture| {
                let bytes = std::mem::size_of::<crate::engine::package::world::ProbeCapture>()
                    .saturating_add(std::mem::size_of::<usize>().saturating_mul(2))
                    .saturating_add(allocation_bytes(&capture.points))
                    .saturating_add(allocation_bytes(&capture.chains));
                capture.chains.iter().fold(bytes, |sum, chain| {
                    chain.iter().fold(
                        sum.saturating_add(allocation_bytes(chain)),
                        |chain_bytes, faces| {
                            faces.iter().fold(chain_bytes, |face_bytes, face| {
                                face_bytes.saturating_add(allocation_bytes(face))
                            })
                        },
                    )
                })
            })
            .fold(0_usize, usize::saturating_add);
        std::mem::size_of::<Self>()
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(2))
            .saturating_add(self.build.retained_bytes())
            .saturating_add(self.collision.retained_heap_bytes())
            .saturating_add(self.navigation.retained_heap_bytes())
            .saturating_add(probe_bytes)
    }
}

const fn allocation_bytes<T>(values: &Vec<T>) -> usize {
    values.capacity().saturating_mul(std::mem::size_of::<T>())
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
            .position(|(stored, _, _)| stored == key)?;
        let entry = self.entries.remove(position)?;
        let records = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(records)
    }

    fn insert(&mut self, key: PackageKey, records: Arc<PreparedRecords>) {
        self.insert_with_limits(key, records, 3, 192 * 1024 * 1024);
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

pub struct Loader {
    worker: Worker<Option<Request>, PreparedWorld>,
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
        .retain(|(previous, _, _)| previous.revision.allows_reuse(&key.revision));
    builds.get(key).or_else(|| {
        identities.iter().find_map(|(previous, records)| {
            (previous.quality == key.quality && previous.revision.allows_reuse(&key.revision))
                .then(|| records.upgrade())
                .flatten()
        })
    })
}

/// Propagates a worker-panic join failure as an ordinary preparation error.
fn joined_variant(
    joined: std::thread::Result<Result<crate::engine::package::world::LoadedVariant, String>>,
) -> Result<crate::engine::package::world::LoadedVariant, String> {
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
) -> Result<Option<PreparedWorld>, String> {
    // The request's readers and scoped decode threads finish before this drops.
    let _temporary_archive = request.temporary_archive;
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
    // An installable entry's variant cache key is known before the read, so a
    // repeated load can skip the compiled-variant read entirely.
    let mut planned: Option<(PackageKey, Option<Arc<PreparedRecords>>)> = None;
    // The variant records, already read while the level's own assets resolved.
    let mut prefetched_variant: Option<crate::engine::package::world::LoadedVariant> = None;
    let prepare_physical = matches!(&request.source, Source::Entry(_, _));
    let mut installation = None;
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
            installation = Some((original, canonical));
            let key = PackageKey::for_entry(&entry, request.lightmaps)?;
            identity.check_revision(&key.revision)?;
            let reusable = reusable_records(&key, builds, identities);
            // Validate semantics/catalog/dependencies once per request. Both
            // consumers use this snapshot; the variant reader still checks its
            // freshly opened archive's manifest and every payload hash.
            let inputs = key.revision.open_for_play(&entry.path, &entry.id)?;
            let pixels = if reusable.is_some() {
                manager.resolve_opened_level(&entry, &inputs)?
            } else {
                ensure_variant_supported(&entry, &inputs.opened().manifest, key.quality)?;
                // The level's texture pixels and the compiled variant come from
                // different files and caches, so read them concurrently: a load
                // pays the longer half instead of their sum. Phase::Reading
                // spans both halves; the Geometry boundary follows the join.
                let (resolution, variant) = std::thread::scope(|scope| {
                    let budget = crate::engine::resources::current();
                    let reader = scope.spawn(|| {
                        let _variant_scope = crate::engine::resources::enter(budget);
                        inputs.load_variant(&entry.path, key.quality, assets)
                    });
                    let pixels = manager.resolve_opened_level(&entry, &inputs);
                    (pixels, reader.join())
                });
                // A failed level keeps its own error; the variant read reports
                // only when the level itself was readable.
                let resolved = resolution?;
                prefetched_variant = Some(joined_variant(variant)?);
                resolved
            };
            let loaded = pixels.assemble(entry, inputs.into_opened())?;
            planned = Some((key, reusable));
            loaded
        }
        Source::Retained(loaded, _) => *loaded,
    };
    if loaded.level.requires_full_lighting && request.lightmaps != LightmapQuality::Full {
        return Err(format!(
            "{} requires Full lighting for its authored circuits. Choose Lightmaps: Full and open the map again.",
            loaded.level.name
        ));
    }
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
        let key = PackageKey::for_entry(&loaded.entry, request.lightmaps)?;
        let reusable = reusable_records(&key, builds, identities);
        (key, reusable)
    };
    // Semantics, prepared records and the cache key must describe the same
    // manifest, including retained worlds used for graphics-only changes.
    key.check_loaded(&loaded)?;
    crate::engine::logging::info(format_args!(
        "[loading] package identity level={} variant={} sha256={} source={}",
        loaded.level.id,
        request.lightmaps.name(),
        key.revision.manifest_sha256(),
        loaded.entry.path.display()
    ));
    // Variant decoding synchronizes model ownership on cache misses. Hits also
    // release unrelated models and retain only this request's dependency hashes.
    if reusable.is_some() {
        let (current, requested_manifest) = PackageRevision::inspect_entry(&loaded.entry)?;
        if !key.revision.allows_reuse(&current) {
            return Err("Map package changed during loading; select the map again".into());
        }
        assets.synchronize_dependencies(&requested_manifest.dependencies);
    }
    let cache_hit = reusable.is_some();
    let records = if let Some(records) = reusable {
        crate::engine::logging::info(format_args!(
            "[loading] compiled-cache hit level={} variant={}",
            loaded.level.id,
            request.lightmaps.name()
        ));
        records
    } else {
        crate::engine::logging::info(format_args!(
            "[loading] compiled-cache miss level={} variant={}",
            loaded.level.id,
            request.lightmaps.name()
        ));
        let variant = match prefetched_variant {
            Some(variant) => variant,
            None => load_entry_variant(&loaded.entry, &key, assets)?,
        };
        if !request.lightmaps.is_off() {
            crate::engine::package::world::validate_probe_captures(
                &variant.mesh,
                &loaded.materials,
                &variant.probes,
            )?;
        }
        let build = Arc::new(LevelBuild {
            static_light_off: variant.static_light_off,
            mesh: Arc::new(variant.mesh),
            batches: variant.props,
            lighting: variant.lighting,
            timings: crate::engine::render::BuildTimings::default(),
            lightmaps: variant.lightmaps,
            probes: variant.irradiance,
            lightmap_millis: 0.0,
        });
        let records = Arc::new(PreparedRecords {
            build,
            collision: variant.collision,
            navigation: crate::engine::nav::NavMesh::from_record(variant.navigation)
                .map_err(|error| format!("navigation record: {error}"))?,
            probes: variant.probes,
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
    let cargo = request.cargo.apply(&mut loaded.level, &loaded.catalog)?;
    crate::engine::loader::validate_level(&loaded.level)?;
    let navigation = records.navigation.clone();
    let collision = CollisionWorld::from_compiled_playable(
        &loaded.level,
        records.collision.clone(),
        navigation,
    )?
    .with_ground_materials(&loaded.level, &loaded.materials);
    collision.world.validate_guest_capability()?;
    let mut physical_timer = crate::engine::perf::loading::StageTimer::new("prepare");
    let physical = if prepare_physical {
        let mut items =
            super::item_runtime::PreparedItems::prepare(&loaded, &collision.walls, assets)?;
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
    if !control.checkpoint(Phase::Characters) {
        return Ok(None);
    }
    if crate::engine::level::zombie_horde::enabled(&loaded.level) {
        crate::engine::level::zombie_horde::validate_zombie_assets(
            &loaded.level,
            loaded.catalog.assets(),
            assets,
        )?;
    }
    let characters = CharacterScene::spawn_characters_with_field(
        &loaded.level,
        loaded.catalog.as_ref(),
        assets,
        &records.build.lighting,
        records.build.probes.as_deref(),
    );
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
    let transport = crate::engine::render::prepare_runtime_transport(&loaded, &records.build);
    timer.step("runtime-visibility");
    let geometry = crate::engine::render::PreparedGeometry::new(&loaded, &records.build, false)?;
    timer.step("world-pack-occlusion");
    let caustics =
        crate::engine::render::PreparedCaustics::prepare(&loaded.level, &records.build.lighting);
    timer.step("caustics");
    crate::engine::resources::checkpoint()?;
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
    Ok(Some(PreparedWorld {
        cargo,
        geometry,
        caustics,
        transport,
        preparation_millis: started.elapsed().as_secs_f64() * 1000.0,
        cache_hit,
        loaded,
        canonical,
        revision: key.revision,
        build: Arc::clone(&records.build),
        collision,
        physical,
        characters,
        assets: assets.clone(),
        lightmaps: request.lightmaps,
        probes: records.probes.clone(),
        lease: PreparedLease {
            records,
            transport: transport_probe,
        },
    }))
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
    pub fn request(&mut self, request: Request) -> Result<u64, String> {
        self.worker.request(Some(request))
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
    pub fn poll(&mut self) -> Option<(u64, Result<PreparedWorld, String>)> {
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

/// Decodes one package variant from its discovered disk path.
///
/// A package that does not declare the requested variant cannot serve it at
/// any quality, so the error is the actionable one: it names the package, the
/// variant it lacks and the variants it has, so the player can pick a
/// supported Lightmaps setting instead of only seeing the load fail.
fn load_entry_variant(
    entry: &LevelEntry,
    key: &PackageKey,
    assets: &mut PropAssets,
) -> Result<crate::engine::package::world::LoadedVariant, String> {
    match entry.source_type {
        LevelSourceType::Bundled | LevelSourceType::Installed => {
            let inputs = key.revision.open_for_play(&entry.path, &entry.id)?;
            ensure_variant_supported(entry, &inputs.opened().manifest, key.quality)?;
            inputs.load_variant(&entry.path, key.quality, assets)
        }
    }
}

/// The actionable error for a package that cannot serve `quality`.
///
/// `Ok(())` when the variant exists. The message names the package, the
/// missing variant and every variant the package does provide, including the
/// compiler command that would add it, because an unsupported selection is a
/// content fact the player has to be told about — never a reason to silently
/// rewrite the selection.
fn ensure_variant_supported(
    entry: &LevelEntry,
    manifest: &crate::engine::package::manifest::Manifest,
    quality: LightmapQuality,
) -> Result<(), String> {
    if manifest.variant(quality.name()).is_some() {
        return Ok(());
    }
    let available: Vec<&str> = manifest
        .variants
        .iter()
        .map(|variant| variant.lightmap_quality.as_str())
        .collect();
    let available_variants = if available.is_empty() {
        "none".to_string()
    } else {
        available.join(", ")
    };
    Err(format!(
        "package '{}' ({}) has no '{}' lightmap variant; it provides {}. \
         Choose a Lighting setting it provides, or rebuild it with \
         'places-map-compiler build <source> --variants off,full'",
        manifest.id,
        entry.path.display(),
        quality.name(),
        available_variants
    ))
}
