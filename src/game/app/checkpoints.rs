//! Game policy around stable frame boundaries and the existing cancellable loader.
use super::{FrameLoop, LoadIntent, loading};
use crate::engine::loader::LevelEntry;
use crate::engine::package::world::PackageRevision;
use crate::game::persistence::WriteOutcome;
use crate::game::persistence::campaign::{Binding, CampaignSave, Installation, Notice};
use crate::game::persistence::checkpoint::{self, Captured, PackageGuard, Snapshot, Target};

#[derive(Default)]
pub(super) struct Session {
    pub request: Option<String>,
    pub pending: Option<(String, f32)>,
    pub last_requested: Option<String>,
    pub resume: Option<Resume>,
    pub live_revision: Option<PackageRevision>,
    pub(super) offered: Option<Offer>,
    pub(super) waiting: Option<Selection>,
}

pub(super) enum Selection {
    Resume,
    Explore(LevelEntry),
}

pub(super) struct Offer {
    entry: LevelEntry,
    target: Target,
    checksum: Option<String>,
    label: String,
}

impl Offer {
    pub(super) fn probe(
        entry: LevelEntry,
        canonical: std::path::PathBuf,
        inputs: &crate::engine::package::world::PlayInputs,
    ) -> Result<Option<Self>, String> {
        let _work = crate::engine::perf::workload::span("checkpoint_probe", 1);
        let target = Target::from_package(
            &entry,
            canonical,
            inputs.opened().project_id.as_deref(),
            inputs.revision().clone(),
        );
        target.verify_current()?;
        let (label, checksum) = match checkpoint::read(&target.identity) {
            Ok(None) => return Ok(None),
            Ok(Some(saved)) => {
                let suffix = if saved.recovered {
                    " (recovered previous save)"
                } else {
                    ""
                };
                (format!("{}{suffix}", saved.name), Some(saved.checksum))
            }
            Err(problem) => (problem, None),
        };
        target.verify_current()?;
        Ok(Some(Self {
            entry,
            target,
            checksum,
            label,
        }))
    }
}

pub(super) struct Resume {
    target: Target,
    pub snapshot: Snapshot,
    checksum: String,
    binding: Option<Binding>,
    pub deferred: Option<(u64, Box<loading::PreparedWorld>)>,
    pub package: PackageGuard,
}

impl Resume {
    pub(super) fn try_bind(&mut self, campaign: &CampaignSave) -> Result<bool, String> {
        self.target.verify_current()?;
        let generation = self.snapshot.campaign_generation;
        if let Some(binding) = &self.binding {
            campaign.validate_resume(binding, generation)?;
            return Ok(true);
        }
        let Some(binding) =
            campaign.prepare_visit(self.target.installation.clone(), Some(generation))?
        else {
            return Ok(false);
        };
        let path = self.target.identity.path_in(binding.directory()?);
        checkpoint::verify_selection(&path, &self.target.identity, &self.checksum)?;
        self.target.verify_current()?;
        self.binding = Some(binding);
        Ok(true)
    }

    pub(super) fn matches_source(&self, source: &loading::Source) -> bool {
        source.matches_checkpoint(
            &self.target.installation.canonical,
            &self.target.identity.level,
            &self.target.revision,
        )
    }
}

impl FrameLoop<'_> {
    pub(super) fn offer_checkpoint(&mut self, entry: LevelEntry) {
        self.checkpoints.resume = None;
        self.checkpoints.offered = None;
        if !self.campaign.idle() {
            self.checkpoints.waiting = Some(Selection::Explore(entry));
            return;
        }
        self.request_load(loading::Source::explore(entry), LoadIntent::Play);
        self.ui_state.pointer.invalidate();
    }

    pub(super) fn show_checkpoint_offer(&mut self, offer: Offer) {
        self.load_intent = None;
        self.load_source = None;
        self.load_phase = None;
        self.game.set_app_state(self.load_return_state);
        self.game.reset_timing();
        self.ui_state.clear_status();
        let available = offer.checksum.is_some();
        self.ui_state.resume_offer = Some((offer.label.clone(), available));
        self.ui_state.resume_index = usize::from(!available);
        self.trace
            .record("checkpoint_offer", self.load_generation, &offer.entry.id);
        self.checkpoints.offered = Some(offer);
        self.ui_state.pointer.invalidate();
    }

    pub(super) fn activate_checkpoint_offer(&mut self) {
        let index = self.ui_state.resume_index;
        if index == 0
            && self
                .ui_state
                .resume_offer
                .as_ref()
                .is_none_or(|(_, available)| !*available)
        {
            return;
        }
        if index == 2 {
            self.ui_state.resume_offer = None;
            self.checkpoints.offered = None;
            return;
        }
        let Some(Offer {
            entry,
            target,
            checksum,
            label: _,
        }) = self.checkpoints.offered.take()
        else {
            return;
        };
        self.ui_state.resume_offer = None;
        self.checkpoints.resume = None;
        let result = if index == 0 {
            checksum
                .ok_or_else(|| "No verified checkpoint offer".to_string())
                .and_then(|digest| self.select_resume(entry, target, Some(&digest)))
        } else {
            // Starting over also binds the exact selected installation. A
            // newly replaced save requires a fresh decision.
            target.verify_current().and_then(|()| {
                let current = checkpoint::read(&target.identity);
                match (&checksum, current) {
                    (Some(expected), Ok(Some(saved))) if *expected == saved.checksum => {}
                    (None, Err(_)) => {}
                    _ => {
                        return Err(
                            "Checkpoint changed while selecting the level. Select it again.".into(),
                        );
                    }
                }
                Ok(loading::Source::exact_at(
                    entry,
                    target.revision,
                    target.installation.canonical,
                ))
            })
        };
        match result {
            Ok(source) => self.request_load(source, LoadIntent::Play),
            Err(problem) => self.ui_state.set_status(problem, true),
        }
    }

    fn select_resume(
        &mut self,
        mut entry: LevelEntry,
        target: Target,
        offered: Option<&str>,
    ) -> Result<loading::Source, String> {
        let package = target.hold_package()?;
        let saved =
            checkpoint::read(&target.identity)?.ok_or("No checkpoint exists for this level")?;
        if offered.is_some_and(|expected| expected != saved.checksum) {
            return Err("Checkpoint changed while selecting the level. Select it again.".into());
        }
        entry.path.clone_from(&target.installation.canonical);
        let source = loading::Source::exact(entry, target.revision.clone());
        let mut resume = Resume {
            target,
            snapshot: saved.snapshot,
            checksum: saved.checksum,
            binding: None,
            deferred: None,
            package,
        };
        let _ready = resume.try_bind(&self.campaign)?;
        self.checkpoints.resume = Some(resume);
        Ok(source)
    }

    pub(super) fn resume_current_checkpoint(&mut self) {
        if !self.campaign.idle() {
            self.checkpoints.waiting = Some(Selection::Resume);
            return;
        }
        let Some(loaded) = self.current_level.as_ref() else {
            return;
        };
        let entry = loaded.entry.clone();
        let result = self
            .live_target()
            .and_then(|target| self.select_resume(entry, target, None));
        match result {
            Ok(source) => self.request_load(source, LoadIntent::Play),
            Err(problem) => self.checkpoint_notice(&format!("Resume unavailable: {problem}")),
        }
    }

    pub(super) fn prepare_checkpoint_resume(
        &self,
        prepared: &mut loading::PreparedWorld,
    ) -> Result<(Option<Box<crate::game::Game>>, Option<Snapshot>), String> {
        // A settings rebuild keeps the running Game and its passengers.
        // It must not test an unrelated arrival at the authored spawn.
        if matches!(self.load_intent, Some(LoadIntent::Graphics)) {
            return Ok((None, None));
        }
        let play_here = if self.launch_overrides
            && self.checkpoints.resume.is_none()
            && prepared.loaded.prop_hunt.is_none()
        {
            std::env::var("PLACES_PLAY_HERE")
                .ok()
                .map(|value| {
                    crate::game::session::spawn::Pose::parse(&value)
                        .ok_or("Invalid Play here launch pose")
                })
                .transpose()?
        } else {
            None
        };
        if play_here.is_some()
            || self.elevator_arrival.is_some()
            || self.linked_arrival.is_some()
            || prepared.cargo.has_host(&prepared.loaded.level.id)
                && self.checkpoints.resume.is_none()
        {
            return self.prepare_arrival(prepared, play_here);
        }
        let Some(resume) = self.checkpoints.resume.as_ref() else {
            return Ok((None, None));
        };
        let canonical = prepared
            .canonical
            .as_deref()
            .ok_or("Checkpoint needs a verified installation")?;
        resume
            .target
            .check_loaded(&prepared.loaded, canonical, &prepared.revision)?;
        prepared.loaded.entry.path = resume.target.installation.original().to_path_buf();
        let snapshot = &resume.snapshot;
        let collision = std::mem::take(&mut prepared.collision);
        let mut candidate = crate::game::Game::from_prepared(
            crate::game::session::spawn::installed_spawn(&prepared.loaded.level, collision.floor()),
            prepared.loaded.level.spawn.yaw_degrees.to_radians(),
            collision,
        );
        candidate
            .entities_mut()
            .restore_checkpoint(&snapshot.world)?;
        candidate.restore_checkpoint_player(&snapshot.player)?;
        let eye = candidate.player_position;
        candidate.entities_mut().restore_checkpoint_light_holds(eye);
        if let Some(items) = prepared.physical.as_mut() {
            items.world.restore_player_checkpoint(
                &items.authored,
                &snapshot.items,
                super::item_runtime::player_context(&candidate),
            )?;
            candidate.entities_mut().sync_item_obstacles(&items.world);
        } else if !snapshot.items.is_empty() {
            return Err("Checkpoint needs a fresh physical world".into());
        }
        candidate.validate_restored_guests()?;
        Ok((Some(Box::new(candidate)), Some(snapshot.clone())))
    }

    pub(super) fn finish_checkpoint(&mut self) {
        let requested = self.checkpoints.request.take();
        if requested != self.checkpoints.last_requested {
            self.checkpoints.last_requested.clone_from(&requested);
            if let Some(name) = requested {
                self.checkpoints.pending = Some((name, 0.0));
            }
        }
        if !self.gameplay_active() {
            self.checkpoints.pending = None;
            self.checkpoints.last_requested = None;
            return;
        }
        let Some((name, age)) = self.checkpoints.pending.take() else {
            return;
        };
        if !self.game.entities().checkpoint_events_settled() && age < 2.0 {
            self.checkpoints.pending = Some((name, age + self.game.sim_delta_seconds()));
            return;
        }
        let dispatch = crate::engine::perf::workload::span("checkpoint_dispatch", 1);
        let generation = self.load_generation;
        let queued = self
            .capture_checkpoint()
            .and_then(|save| self.campaign.checkpoint(generation, name, save));
        drop(dispatch);
        match queued {
            Ok(()) => self.trace.record("checkpoint_queued", generation, ""),
            Err(problem) => {
                self.checkpoint_notice(&format!("Checkpoint not saved: {problem}"));
                self.trace_world("checkpoint_refused");
            }
        }
    }

    fn live_target(&self) -> Result<Target, String> {
        let loaded = self.current_level.as_ref().ok_or("No active level")?;
        let revision = self
            .checkpoints
            .live_revision
            .as_ref()
            .ok_or("No verified live package revision")?;
        Target::for_level(loaded, self.campaign.installation()?, revision)
    }

    fn capture_checkpoint(&self) -> Result<Captured, String> {
        let _capture = crate::engine::perf::workload::span("checkpoint_capture", 1);
        let generation = self.campaign.checkpoint_generation()?;
        let target = self.live_target()?;
        let loaded = self.current_level.as_ref().ok_or("No active level")?;
        let capture = crate::engine::perf::workload::span("checkpoint_state", 1);
        let mut cargo = self.elevator_cargo.clone();
        cargo.refresh(&loaded.level, self.game, &self.items)?;
        let snapshot = Snapshot {
            elevator_cargo: cargo,
            campaign_generation: generation,
            player: self.game.checkpoint_player()?,
            world: self.game.entities().checkpoint()?,
            items: self.items.world.checkpoint_for_player(
                &self.items.authored,
                super::item_runtime::player_context(self.game),
            )?,
            flashlight: self.flashlight.is_on(),
        };
        drop(capture);
        Ok(Captured {
            target,
            loaded: loaded.clone(),
            snapshot,
        })
    }

    fn report_save(&mut self, notice: Notice) {
        let (generation, name, result) = match notice {
            Notice::Collection(message) => {
                crate::engine::logging::warn(&message);
                self.checkpoint_notice(&message);
                return;
            }
            Notice::Checkpoint {
                generation,
                name,
                result,
            } => (generation, name, result),
        };
        let (event, message) = match result {
            Ok(WriteOutcome::Written) => ("checkpoint_saved", format!("Checkpoint saved: {name}")),
            Ok(WriteOutcome::WrittenUnconfirmed(problem)) => (
                "checkpoint_written_unconfirmed",
                format!("Checkpoint written, durability not confirmed: {problem}"),
            ),
            Err(problem) => (
                "checkpoint_refused",
                format!("Checkpoint not saved: {problem}"),
            ),
        };
        if generation == self.load_generation && self.current_level.is_some() {
            self.checkpoint_notice(&message);
            self.trace_world(event);
        } else {
            // Never attribute a late acknowledgement to another visit.
            crate::engine::logging::info(&message);
            self.trace.record(event, generation, &message);
        }
    }

    pub(super) fn poll_saves(&mut self, shutting_down: bool) -> bool {
        if !shutting_down && self.campaign.idle() && self.checkpoints.waiting.is_none() {
            return true;
        }
        loop {
            match self.campaign.poll(shutting_down) {
                Ok(Some(notice)) => self.report_save(notice),
                Ok(None) => break,
                Err(problem) => {
                    self.fatal_error = Some(problem);
                    self.game.stop();
                    return true;
                }
            }
        }
        if let Some(problem) = self.campaign.flush() {
            self.checkpoint_notice(&problem);
        }
        if !self.campaign.idle() {
            return false;
        }
        if !shutting_down && let Some(selection) = self.checkpoints.waiting.take() {
            match selection {
                Selection::Explore(entry) => self.offer_checkpoint(entry),
                Selection::Resume => self.resume_current_checkpoint(),
            }
        }
        true
    }

    /// Before upload, establish and retain the authoritative receipt. CPU
    /// preparation is provisional while another process owns the sidecar.
    pub(super) fn prepare_campaign_upload(&mut self) -> Result<bool, String> {
        let Some(pending) = self.pending_commit.as_mut() else {
            return Ok(false);
        };
        if matches!(pending.intent, LoadIntent::Graphics) {
            return Ok(true);
        }
        let canonical = pending
            .canonical
            .as_deref()
            .ok_or("Level has no verified installation")?;
        if let Some(snapshot) = &pending.checkpoint {
            let resume = self
                .checkpoints
                .resume
                .as_ref()
                .ok_or("Checkpoint selection was superseded")?;
            let binding = pending
                .campaign
                .as_ref()
                .ok_or("Checkpoint receipt was superseded")?;
            resume
                .target
                .check_loaded(&pending.loaded, canonical, &pending.revision)?;
            self.campaign
                .validate_resume(binding, snapshot.campaign_generation)?;
            return Ok(true);
        }
        if pending.campaign.is_none() {
            let installation = Installation::new(
                pending.loaded.entry.path.clone(),
                canonical.to_path_buf(),
                pending.loaded.project_id.as_deref(),
                &pending.loaded.level.id,
            );
            installation.verify_path()?;
            pending.campaign = self.campaign.prepare_visit(installation, None)?;
        }
        if let Some(binding) = pending.campaign.as_ref() {
            binding.installation().verify_path()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn take_resume_binding(&mut self) -> Option<Binding> {
        self.checkpoints.resume.as_mut()?.binding.take()
    }

    pub(super) fn checkpoint_notice(&mut self, message: &str) {
        crate::engine::logging::info(message);
        self.subtitles.push("CHECKPOINT".into(), &[message.into()]);
    }
}

impl FrameLoop<'_> {
    pub(super) fn prepare_resume_or_report(
        &mut self,
        id: u64,
        prepared: &mut loading::PreparedWorld,
    ) -> Option<(Option<Box<crate::game::Game>>, Option<Snapshot>)> {
        match self.prepare_checkpoint_resume(prepared) {
            Ok(resumption) => Some(resumption),
            Err(error) => {
                self.recover_from_preparation_failure(id, &error);
                None
            }
        }
    }
}
