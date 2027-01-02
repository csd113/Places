//! Keeps save and compiler failures available after transient status changes.

mod error_log;

use crate::editor::App;
use crate::editor::actions::Popup;
use crate::editor::process::CompileJob;
use crate::editor::ui::{self, Action, Hit, Paint};

const PAGE_ROWS: usize = 15;

impl Popup {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only panels that own a local draft error supply an input diagnostic."
    )]
    pub(in crate::editor) fn draft_issue(&self) -> Option<(&'static str, &str, Option<Action>)> {
        use ui::Action as A;
        Some(match self {
            Self::ProjectText {
                error: Some(message),
                field: _,
                value: _,
            } => ("project", message.as_str(), Some(A::ProjectInput)),
            Self::AuthoringForm(draft) => {
                let (message, index) = draft.diagnostic()?;
                (
                    "authoring",
                    message,
                    index.map(|i| A::Author(crate::editor::authoring::Command::Field(i))),
                )
            }
            Self::Reuse(draft) => {
                let (message, index) = draft.diagnostic()?;
                (
                    "reuse",
                    message,
                    index.map(|i| A::Reuse(crate::editor::tools::reuse::Command::Field(i))),
                )
            }
            Self::Physical(draft) => {
                let (message, field) = draft.diagnostic()?;
                ("prop", message, field.map(A::Physical))
            }
            Self::Logic(draft) => {
                let (message, field) = draft.diagnostic()?;
                ("logic", message, field.map(A::Logic))
            }
            Self::Spawns(draft) => {
                let (message, field) = draft.diagnostic()?;
                ("spawn", message, field.map(A::Spawn))
            }
            Self::Transform(draft) => match draft.error.as_ref()? {
                crate::editor::tools::transform::Error::Field(index) => (
                    "transform",
                    "Enter a finite number in the highlighted transform field.",
                    Some(A::TransformField(*index)),
                ),
                crate::editor::tools::transform::Error::Pose(message) => {
                    ("transform", message.as_str(), None)
                }
            },
            Self::PropHunt(panel) => {
                let field = panel.input.as_ref().map(|input| {
                    A::PropHunt(crate::editor::tools::prop_hunt::Command::Edit(input.field))
                });
                ("prop-hunt", panel.error.as_deref()?, field)
            }
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum Kind {
    Save,
    FinalBuild,
    Export,
    UpdatePackage,
    Check,
    Recover,
    OpenPackage,
    Operation,
}

impl Kind {
    pub(in crate::editor) const fn label(self) -> &'static str {
        match self {
            Self::Save => "Save",
            Self::FinalBuild => "Build Map",
            Self::Export => "Complete project export",
            Self::UpdatePackage => "Package update",
            Self::Check => "Project check",
            Self::Recover => "Source recovery",
            Self::OpenPackage => "Open package",
            Self::Operation => "Editor operation",
        }
    }

    pub(in crate::editor) const fn saves_before_compile(self) -> bool {
        matches!(
            self,
            Self::FinalBuild | Self::Export | Self::UpdatePackage | Self::Check
        )
    }

    pub(in crate::editor) const fn publishes_package(self) -> bool {
        matches!(self, Self::FinalBuild | Self::Export | Self::UpdatePackage)
    }
}

#[derive(Clone, Copy)]
pub(in crate::editor) enum Issue {
    Failed,
    CompletionUnconfirmed,
    CancellationUnconfirmed,
    CleanupIncomplete,
}

impl Issue {
    pub(in crate::editor) const fn label(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::CompletionUnconfirmed => "completion unconfirmed",
            Self::CancellationUnconfirmed => "cancellation unconfirmed",
            Self::CleanupIncomplete => "cancelled with temporary files retained",
        }
    }
}

pub(in crate::editor) struct Failure {
    pub kind: Kind,
    pub issue: Issue,
    pub message: String,
    log: Option<error_log::Log>,
    lines: Vec<String>,
    page: usize,
}

impl Failure {
    fn new(kind: Kind, issue: Issue, message: String, log: Option<error_log::Log>) -> Self {
        let lines = wrap(&message, 96);
        Self {
            kind,
            issue,
            message,
            lines,
            log,
            page: 0,
        }
    }

    const fn page_count(&self) -> usize {
        self.lines.len().div_ceil(PAGE_ROWS)
    }

    const fn next_page(&self) -> bool {
        self.page.saturating_add(1) < self.page_count()
    }
}

impl App {
    // Reading build feedback must leave any in-progress edit or popup alone.
    pub(in crate::editor) fn build_feedback_action(
        &mut self,
        action: Action,
        window: &sdl3::video::Window,
    ) -> bool {
        if action == Action::BuildDetails {
            if let Some(job) = &mut self.compile {
                job.details_open = !job.details_open;
            }
        } else if action == Action::CopyBuildError {
            self.copy_build_error(window);
        } else if action == Action::ExportBuildLog {
            self.export_build_log(window);
        } else {
            return false;
        }
        true
    }

    pub(in crate::editor) fn track_compiler_start(
        &mut self,
        kind: Kind,
        result: Result<CompileJob, String>,
    ) -> Result<CompileJob, String> {
        result
            .map(|job| job.captured(self.document.as_ref()))
            .inspect_err(|error| {
                self.retain_operation_failure(
                    kind,
                    format!("{error}\nSource saves completed before starting the compiler."),
                );
            })
    }

    pub(in crate::editor) fn retain_operation_failure(&mut self, kind: Kind, message: String) {
        self.retain_operation_issue(kind, Issue::Failed, message, None);
    }

    pub(in crate::editor) fn retain_operation_issue(
        &mut self,
        kind: Kind,
        issue: Issue,
        mut message: String,
        job: Option<&CompileJob>,
    ) {
        let log = kind
            .publishes_package()
            .then(|| error_log::Log::capture(self, kind, issue, &message, job));
        if let Some(finished) = job {
            if kind.publishes_package() {
                use std::fmt::Write as _;
                let _local = write!(
                    message,
                    "\nPackage destination\n{}",
                    finished.output().display()
                );
            }
            if kind.saves_before_compile() {
                message.push_str("\nSource saves completed before compilation.");
            }
        }
        self.operation_failure = Some(Failure::new(kind, issue, message, log));
    }

    pub(in crate::editor) fn clear_operation_failure(&mut self, kind: Kind) {
        if self
            .operation_failure
            .as_ref()
            .is_some_and(|failure| failure.kind == kind)
        {
            self.operation_failure = None;
            if matches!(self.popup, Some(Popup::OperationDetails)) {
                self.popup = None;
            }
        }
    }

    pub(in crate::editor) fn open_operation_details(&mut self) {
        if let Some(failure) = &mut self.operation_failure {
            failure.page = 0;
            self.popup = Some(Popup::OperationDetails);
        }
    }

    pub(in crate::editor) fn dismiss_operation_details(&mut self) {
        if self
            .operation_failure
            .as_ref()
            .is_some_and(|failure| failure.kind == Kind::Export)
            && let Some(retry) = &mut self.export_retry
        {
            retry.error = None;
        }
        self.operation_failure = None;
        self.popup = None;
    }

    pub(in crate::editor) const fn operation_page(&mut self, forward: bool) {
        if let Some(failure) = &mut self.operation_failure {
            if forward && failure.next_page() {
                failure.page = failure.page.saturating_add(1);
            } else if !forward {
                failure.page = failure.page.saturating_sub(1);
            }
        }
    }
}

pub(in crate::editor) fn draw_details(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let Some(failure) = &app.operation_failure else {
        return;
    };
    ui::dim_window(app, v, 0.65);
    ui::rect(v, [22.0, 30.0, 436.0, 206.0], ui::PANEL);
    ui::text(
        v,
        &format!("{} {}", failure.kind.label(), failure.issue.label()),
        34.0,
        39.0,
        ui::ERROR,
        116,
    );
    if let Some(log) = &failure.log {
        log.draw(v, hits, app.dialog_open);
    }
    for (row, line) in failure
        .lines
        .iter()
        .skip(failure.page.saturating_mul(PAGE_ROWS))
        .take(PAGE_ROWS)
        .enumerate()
    {
        ui::text(v, line, 34.0, row_y(63.0, row), ui::INK, 116);
    }
    if failure.page_count() > 1 {
        for (x, label, forward, enabled) in [
            (34.0, "Previous", false, failure.page > 0),
            (84.0, "Next", true, failure.next_page()),
        ] {
            ui::button(
                v,
                hits,
                [x, 212.0, 46.0, 14.0],
                label,
                Action::OperationPage(forward),
                enabled,
            );
        }
    }
    ui::popup_button(
        v,
        hits,
        [298.0, 212.0, 72.0, 14.0],
        "Dismiss error",
        Action::OperationDismiss,
    );
    ui::popup_button(
        v,
        hits,
        [374.0, 212.0, 72.0, 14.0],
        "Back",
        Action::ClosePopup,
    );
}

pub(in crate::editor) fn draw_field_error(
    v: &mut Paint<'_>,
    message: &str,
    [x, y]: [f32; 2],
    columns: usize,
    rows: usize,
) {
    let mut lines = wrap(message, columns);
    if lines.len() > rows {
        lines.truncate(rows.saturating_sub(1));
        lines.push("More detail is in the terminal.".into());
    }
    let limit = columns.saturating_mul(8).div_ceil(7);
    for (row, line) in lines.iter().enumerate() {
        ui::text(v, line, x, row_y(y, row), ui::ERROR, limit);
    }
}

fn row_y(y: f32, row: usize) -> f32 {
    f32::from(u16::try_from(row).unwrap_or(u16::MAX)).mul_add(9.0, y)
}

fn wrap(message: &str, columns: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for mut paragraph in message.split('\n') {
        while let Some((at, _)) = paragraph.char_indices().nth(columns)
            && let Some(prefix) = paragraph.get(..at)
        {
            let break_at = prefix
                .rfind(char::is_whitespace)
                .filter(|&index| index > 0)
                .unwrap_or(at);
            let Some((line, rest)) = paragraph.split_at_checked(break_at) else {
                break;
            };
            lines.push(line.to_owned());
            paragraph = rest;
        }
        lines.push(paragraph.to_owned());
    }
    lines
}
