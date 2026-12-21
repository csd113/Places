//! Keeps save and compiler failures available after transient status changes.

mod error_log;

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
            Self::FinalBuild => "Build Map",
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
    pub locations: Option<Box<crate::map_compiler::events::Locations>>,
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
            locations: None,
            page: 0,
        }
    }

    const fn rows(&self) -> usize {
        if self.locations.is_some() {
            7
        } else {
            PAGE_ROWS
        }
    }

    const fn page_count(&self) -> usize {
        self.lines.len().div_ceil(self.rows())
    }

    const fn next_page(&self) -> bool {
        self.page.saturating_add(1) < self.page_count()
    }
}

impl App {
    // Reading build feedback must leave any in-progress edit or popup alone.
    pub(super) fn bake_feedback_action(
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
        self.retain_operation_issue(kind, Issue::Failed, message, None);
    }

    pub(super) fn retain_operation_issue(
        &mut self,
        kind: Kind,
        issue: Issue,
        mut message: String,
        job: Option<&CompileJob>,
    ) {
        self.viewport.clear_bake_marker();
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

    pub(super) fn clear_operation_failure(&mut self, kind: Kind) {
        if self.operation_failure.as_ref().is_some_and(|failure| {
            failure.kind == kind || (kind.publishes_package() && failure.locations.is_some())
        }) {
            self.viewport.clear_bake_marker();
            self.operation_failure = None;
            if matches!(self.popup, Some(Popup::OperationDetails)) {
                self.popup = None;
            }
        }
    }

    pub(super) fn focus_bake_sample(&mut self, index: usize) {
        let Some(locations) = self
            .operation_failure
            .as_ref()
            .and_then(|f| f.locations.as_ref())
        else {
            return;
        };
        let Some(point) = locations.coverage.samples.get(index) else {
            return;
        };
        let Some(doc) = &self.document else {
            return;
        };
        if !doc.matches_bake(&locations.level, &locations.level_hash)
            || !self.viewport.document_scene_ready()
        {
            self.status = format!(
                "Open the unchanged saved level {} and wait for the scene before focusing.",
                locations.level
            );
            self.popup = None;
            return;
        }
        self.selected = point.triangle.map_or_else(
            || {
                point
                    .room
                    .filter(|&room| room < doc.level().rooms.len())
                    .map(super::document::ObjectId::Room)
            },
            |triangle| self.viewport.surface_owner(triangle),
        );
        let label = self
            .selected
            .and_then(|id| doc.objects().iter().find(|object| object.id == id))
            .map_or("location only", |o| o.label.as_str());
        self.viewport.select(self.selected);
        self.viewport
            .frame_bake_sample(point.position, point.triangle);
        self.status = format!(
            "{} #{} at {:.3?} m / {label} / affected location, cause unknown",
            point.pass, point.index, point.position
        );
        self.popup = None;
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
        self.viewport.clear_bake_marker();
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
        .skip(failure.page.saturating_mul(failure.rows()))
        .take(failure.rows())
        .enumerate()
    {
        ui::text(v, line, 34.0, row_y(63.0, row), ui::INK, 116);
    }
    if let Some(locations) = &failure.locations {
        ui::text(
            v,
            &format!(
                "Affected samples in {} / click to focus / cause unknown",
                locations.level
            ),
            34.0,
            128.0,
            ui::ACCENT,
            110,
        );
        for (i, p) in locations.coverage.samples.iter().enumerate() {
            let room = p.room.map_or_else(String::new, |index| {
                format!(" Room{}", index.saturating_add(1))
            });
            let surface = p
                .surface
                .map_or_else(String::new, |t| format!(" triangle {t}"));
            let label = format!(
                "Focus  {} #{}  {:.2?} m{room}{surface}",
                p.pass, p.index, p.position
            );
            ui::popup_button(
                v,
                hits,
                [
                    34.0,
                    f32::from(u8::try_from(i).unwrap_or(0)).mul_add(11.5, 138.0),
                    412.0,
                    10.5,
                ],
                &label,
                Action::OperationFocus(i),
            );
        }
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
