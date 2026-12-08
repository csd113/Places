//! Keeps save and compiler failures available after transient status changes.

use super::App;
use super::actions::Popup;
use super::process::CompileJob;
use super::ui::{self, Action, Hit};
use crate::engine::render::Vertex;

const PAGE_ROWS: usize = 15;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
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
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Save => "Save",
            Self::FinalBuild => "Final build",
            Self::Export => "Complete project export",
            Self::UpdatePackage => "Package update",
            Self::Check => "Project check",
            Self::Recover => "Source recovery",
            Self::OpenPackage => "Open package",
            Self::Operation => "Editor operation",
        }
    }

    pub(super) const fn saves_before_compile(self) -> bool {
        matches!(
            self,
            Self::FinalBuild | Self::Export | Self::UpdatePackage | Self::Check
        )
    }

    pub(super) const fn publishes_package(self) -> bool {
        matches!(self, Self::FinalBuild | Self::Export | Self::UpdatePackage)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Issue {
    Failed,
    CompletionUnconfirmed,
    CancellationUnconfirmed,
}

impl Issue {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::CompletionUnconfirmed => "completion unconfirmed",
            Self::CancellationUnconfirmed => "cancellation unconfirmed",
        }
    }
}

pub(super) struct Failure {
    pub kind: Kind,
    pub issue: Issue,
    pub message: String,
    lines: Vec<String>,
    page: usize,
}

impl Failure {
    fn new(kind: Kind, issue: Issue, message: String) -> Self {
        let lines = wrap(&message, 96);
        Self {
            kind,
            issue,
            message,
            lines,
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
    pub(super) fn track_compiler_start(
        &mut self,
        kind: Kind,
        result: Result<CompileJob, String>,
    ) -> Result<CompileJob, String> {
        result.inspect_err(|error| {
            self.retain_operation_failure(
                kind,
                format!("{error}\nSource saves completed before starting the compiler."),
            );
        })
    }

    pub(super) fn retain_operation_failure(&mut self, kind: Kind, message: String) {
        self.retain_operation_issue(kind, Issue::Failed, message);
    }

    pub(super) fn retain_operation_issue(&mut self, kind: Kind, issue: Issue, message: String) {
        self.operation_failure = Some(Failure::new(kind, issue, message));
    }

    pub(super) fn clear_operation_failure(&mut self, kind: Kind) {
        if self
            .operation_failure
            .as_ref()
            .is_some_and(|failure| failure.kind == kind)
        {
            self.operation_failure = None;
        }
    }

    pub(super) fn open_operation_details(&mut self) {
        if let Some(failure) = &mut self.operation_failure {
            failure.page = 0;
            self.popup = Some(Popup::OperationDetails);
        }
    }

    pub(super) fn dismiss_operation_details(&mut self) {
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

    pub(super) const fn operation_page(&mut self, forward: bool) {
        if let Some(failure) = &mut self.operation_failure {
            if forward && failure.next_page() {
                failure.page = failure.page.saturating_add(1);
            } else if !forward {
                failure.page = failure.page.saturating_sub(1);
            }
        }
    }
}

pub(super) fn draw_details(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    let Some(failure) = &app.operation_failure else {
        return;
    };
    ui::rect(v, [0.0, 0.0, 480.0, 272.0], [0.0, 0.0, 0.0, 0.65]);
    ui::rect(v, [22.0, 36.0, 436.0, 200.0], ui::PANEL);
    ui::text(
        v,
        &format!("{} {}", failure.kind.label(), failure.issue.label()),
        34.0,
        48.0,
        ui::ERROR,
        116,
    );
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
            (104.0, "Next", true, failure.next_page()),
        ] {
            ui::button(
                v,
                hits,
                [x, 212.0, 64.0, 14.0],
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

pub(super) fn draw_field_error(
    v: &mut Vec<Vertex>,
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
