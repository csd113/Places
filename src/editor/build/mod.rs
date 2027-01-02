//! Build requests, asynchronous job completion and published package state.

pub(super) mod feedback;
pub(super) mod package_session;
pub(super) mod status;

use super::{
    App,
    actions::{Pending, Popup},
    process::{BuildOutcome, CompileJob, PlayOutcome},
    ui::Action,
};
use feedback::{Issue, Kind as OperationKind};

impl App {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only build and play commands belong to this handler."
    )]
    pub(super) fn build_action(&mut self, action: Action) -> Result<bool, String> {
        match action {
            Action::PlayExport => self.play_export()?,
            Action::ExportFolder => self.reveal_export()?,
            Action::Build => {
                self.play_floor_pick = None;
                self.start_build()?;
            }
            Action::Play => {
                self.play_floor_pick = None;
                self.start_play(None)?;
            }
            Action::PlayOptions => {
                if self.compile.is_some() {
                    return Err("A build is already running".into());
                }
                self.play_floor_pick = None;
                self.popup = Some(Popup::PlayOptions);
            }
            Action::PlayerPick => {
                self.retire_construction();
                self.navigation.pick_goal = None;
                self.viewport.cancel_navigation();
                self.popup = None;
                self.ui_focus = None;
                self.play_floor_pick = Some(super::playtest::play_here::FloorTarget::Start);
                self.status = "Player Start  /  Click a visible, clear floor. Face the view direction. Esc cancels.".into();
            }
            Action::PlayerFace => self.aim_player_start()?,
            Action::PlayCamera => self.play_camera()?,
            Action::PlayFloor => {
                if self.compile.is_some() {
                    return Err("A build is already running".into());
                }
                self.popup = None;
                self.play_floor_pick = Some(super::playtest::play_here::FloorTarget::Test);
                self.navigation.pick_goal = None;
                self.viewport.cancel_navigation();
                self.status =
                    "Play here: click a visible floor. Esc cancels; saved spawn stays unchanged."
                        .into();
            }
            Action::Cancel => {
                self.play_floor_pick = None;
                if let Some(job) = &mut self.compile {
                    job.cancel();
                    self.status = "Cancelling safely...".into();
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn start_build(&mut self) -> Result<(), String> {
        if self.compile.is_some() || self.runtime_active() || self.runtime_preparing() {
            return Err("Stop the current test or build before starting Build Map".into());
        }
        if self.package_session.is_some() {
            return self.update_package(None);
        }
        let kind = OperationKind::FinalBuild;
        self.save_for(kind)?;
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let job = CompileJob::start(doc.project(), doc.level_id());
        self.compile = Some(self.track_compiler_start(kind, job)?);

        self.status = "Compiling saved source...".into();

        Ok(())
    }

    pub(super) fn poll_jobs(&mut self) {
        if let Some(result) = self.player.as_mut().and_then(super::process::PlayJob::poll) {
            self.player = None;
            self.invalidate_chrome();
            match result {
                PlayOutcome::Returned => self.status = "Returned from the exported game.".into(),
                PlayOutcome::Stopped => self.status = "Player stopped.".into(),
                PlayOutcome::Failed(message) => self.report(Err(message)),
            }
        }
        if let Some(job) = &mut self.compile {
            if job.cancelling() {
                self.status = "Cancelling at a safe compiler boundary...".into();
            } else if let Some(progress) = job.progress() {
                self.status = format!(
                    "{} / {}{}",
                    progress.source,
                    progress.stage,
                    progress.work.as_ref().map_or_else(
                        || " ...".into(),
                        |work| format!(" {}/{} {}", work.completed, work.total, work.unit)
                    )
                );
            }
            if let Some(outcome) = job.poll()
                && let Some(finished) = self.compile.take()
            {
                self.finish_build(outcome, &finished);
                if std::mem::take(&mut self.close_after_job) && !self.closing {
                    self.request(Pending::Close);
                }
            }
        }
    }

    fn finish_build(&mut self, outcome: BuildOutcome, job: &CompileJob) {
        let output = job.output();
        let project_operation = self.project_operation.take();
        let kind = project_operation.as_ref().map_or(
            OperationKind::FinalBuild,
            super::projects::Operation::feedback_kind,
        );
        match outcome {
            BuildOutcome::Succeeded(report) => {
                self.clear_operation_failure(kind);
                if kind.publishes_package() && self.document.is_some() {
                    if job.member().is_none() {
                        self.complete_export = Some(output.to_owned());
                    }
                    self.last_package = Some(super::build::package_session::Published {
                        publication: job.publication.clone(),
                        path: output.to_owned(),
                        member: job.member().map(str::to_owned),
                        revision: job.revision(),
                    });
                    self.build_status.invalidate();
                }
                if let Some(operation) = project_operation {
                    let result = self.finish_project_operation(operation, output, &report, job);
                    if let Err(error) = &result {
                        self.retain_operation_failure(
                            kind,
                            format!("The compiler reported success. The editor could not finish the operation.\n{error}"),
                        );
                    }
                    self.report(result);
                } else {
                    let result = if report.rebuilt { "Built" } else { "Reused" };
                    self.status = format!(
                        "{result} {} ({} bytes). Project > Play export or Show folder.",
                        output.display(),
                        report.bytes
                    );
                }
                if kind.publishes_package() {
                    if self
                        .document
                        .as_ref()
                        .is_some_and(|doc| doc.is_dirty() || Some(doc.revision()) != job.revision())
                    {
                        self.status
                            .insert_str(0, "This output is from an earlier revision. ");
                    }
                    for warning in &report.warnings {
                        self.status.push(' ');
                        self.status.push_str(warning);
                    }
                }
            }
            BuildOutcome::Failed(error) => {
                if matches!(project_operation, Some(super::projects::Operation::Export)) {
                    self.remember_export_failure(output, &error);
                }
                self.finish_build_issue(kind, Issue::Failed, job, error);
            }
            BuildOutcome::Unconfirmed { error, cancelling } => {
                let (issue, reason) = if cancelling {
                    (
                        Issue::CancellationUnconfirmed,
                        "The compiler did not confirm cancellation.",
                    )
                } else {
                    (
                        Issue::CompletionUnconfirmed,
                        "The compiler did not confirm completion.",
                    )
                };
                let message =
                    format!("{reason} Check the intended output before retrying.\n{error}");
                if matches!(project_operation, Some(super::projects::Operation::Export)) {
                    self.remember_export_failure(output, &message);
                }
                self.finish_build_issue(kind, issue, job, message);
            }
            BuildOutcome::Cancelled { retained: true } => {
                self.finish_build_issue(
                    kind,
                    Issue::CleanupIncomplete,
                    job,
                    job.diagnostics().into(),
                );
            }
            BuildOutcome::Cancelled { retained: false } => {
                let saved = if self.package_session.is_some() && self.has_unsaved_changes() {
                    " Edits are still in the open copy. Use Update to publish them."
                } else if kind.saves_before_compile() {
                    " Saved edits are kept."
                } else {
                    ""
                };
                self.status = format!("{} cancelled.{saved}", kind.label());
            }
        }
    }

    fn finish_build_issue(
        &mut self,
        kind: OperationKind,
        issue: Issue,
        job: &CompileJob,
        error: String,
    ) {
        crate::engine::logging::warn(&error);
        self.status = format!("{} {}.", kind.label(), issue.label());
        self.retain_operation_issue(kind, issue, error, Some(job));
    }
}
