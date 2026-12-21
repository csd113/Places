//! Export the displayed failure, even if the last on-disk receipt has changed.
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use sdl3::dialog::{DialogError, DialogFileFilter, show_save_file_dialog};
use sdl3::video::Window;

use super::{Action, App, CompileJob, Hit, Issue, Kind, Vertex, ui};
use crate::editor::{DialogPurpose, document::persistence::atomic_create};
use crate::map_compiler::events::Progress;

pub(super) struct Log {
    text: Arc<str>,
    notice: Option<Result<String, String>>,
}

impl Log {
    pub(super) fn capture(
        app: &App,
        kind: Kind,
        issue: Issue,
        message: &str,
        finished: Option<&CompileJob>,
    ) -> Self {
        let mut text = format!("Places editor\n{} {}\n", kind.label(), issue.label());
        if let Ok(time) = SystemTime::now().duration_since(UNIX_EPOCH) {
            let _stamp = writeln!(text, "Recorded (Unix ms)  {}", time.as_millis());
        }
        if let Some(doc) = &app.document {
            let _project = writeln!(text, "Project  {}", doc.manifest().name);
            if kind == Kind::FinalBuild && finished.is_none() {
                let _level = writeln!(text, "Open level  {}", doc.level_title());
            }
        }
        let backend = finished
            .and_then(CompileJob::lighting_selection)
            .map_or_else(|| app.bake_preferences.selection(), str::to_owned);
        let _selection = writeln!(text, "Lighting selection  {backend}");
        if let Some(job) = finished {
            let _run = writeln!(
                text,
                "Scope  {}\nElapsed  {} ms",
                job.scope(),
                job.elapsed().as_millis()
            );
            if let Some(progress) = job.progress() {
                progress_lines(&mut text, progress);
            }
            if let Some(name) = job.output().file_name() {
                let _file = writeln!(text, "Package  {}", name.to_string_lossy());
            }
        }
        Self::from_parts(text, message, finished.map_or("", CompileJob::diagnostics))
    }

    fn from_parts(mut text: String, message: &str, diagnostics: &str) -> Self {
        text.push_str("\nError\n");
        // Without a terminal event the editor embeds the stderr tail in the
        // error. Include its relevant lines once through the same filter.
        if !diagnostics.is_empty() && message.contains(diagnostics) {
            text.push_str(&message.replace(diagnostics, "[see compiler diagnostics]"));
        } else {
            text.push_str(message);
        }
        text.push('\n');
        let mut first = true;
        for line in diagnostics.lines().filter(|line| compiler_line(line)) {
            if first {
                text.push_str("\nCompiler diagnostics\n");
                first = false;
            }
            let _line = writeln!(text, "{line}");
        }
        Self {
            text: shareable(&text).into(),
            notice: None,
        }
    }

    pub(super) fn draw(&self, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>, busy: bool) {
        if let Some(notice) = &self.notice {
            let (label, color) = match notice {
                Ok(saved) => (saved, ui::ACCENT),
                Err(error) => (error, ui::ERROR),
            };
            ui::text(v, label, 34.0, 50.0, color, 102);
        }
        ui::button(
            v,
            hits,
            [145.0, 212.0, 40.0, 14.0],
            "Copy log",
            Action::CopyBuildError,
            !busy,
        );
        ui::button(
            v,
            hits,
            [190.0, 212.0, 85.0, 14.0],
            "Export Error Log...",
            Action::ExportBuildLog,
            !busy,
        );
    }

    fn save(&mut self, report: &Arc<str>, selection: Result<Vec<PathBuf>, DialogError>) {
        if !Arc::ptr_eq(report, &self.text) {
            return;
        }
        let path = match selection {
            Ok(paths) => {
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                path
            }
            Err(DialogError::Canceled) => return,
            Err(error) => {
                self.notice = Some(Err(format!("Save dialog failed. {error}")));
                return;
            }
        };
        self.notice = Some(write_report(path, report));
    }
}

fn progress_lines(text: &mut String, p: &Progress) {
    let _stage = writeln!(
        text,
        "Source  {}\nLast reported stage  {}\nSource elapsed  {} ms",
        p.source, p.stage, p.elapsed_millis
    );
    if !p.variant.is_empty() {
        let _variant = writeln!(text, "Lighting variant  {}", p.variant);
    }
    if let Some(w) = &p.work
        && w.total > 0
    {
        let _count = writeln!(
            text,
            "Stage work  {} of {} {}",
            w.completed, w.total, w.unit
        );
    }
}

fn compiler_line(line: &str) -> bool {
    let lower = line.trim_start().to_ascii_lowercase();
    [
        "[bake-",
        "[compiler]",
        "[gpu",
        "[metal",
        "[wgpu",
        "[probe-diagnostics]",
        "thread '",
        "fatal",
        "gpu:",
        "error",
        "warning",
        "caused by:",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn shareable(text: &str) -> String {
    let home = std::env::home_dir();
    let mut output = String::new();
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if [
            "authorization",
            "bearer ",
            "token=",
            "token:",
            "token =",
            "token\":",
            "--token ",
            "password",
            "secret",
            "api_key",
            "api-key",
            "://",
            "ghp_",
            "github_pat_",
            "sk-proj-",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
        {
            output.push_str("[sensitive line omitted]\n");
            continue;
        }
        output.extend(line.chars().filter(|c| !c.is_control()));
        output.push('\n');
    }
    if let Some(path) = home
        .as_deref()
        .and_then(std::path::Path::to_str)
        .filter(|s| s.len() > 1)
    {
        output = output.replace(path, "~");
    }
    output
}

fn write_report(mut path: PathBuf, report: &str) -> Result<String, String> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err("Choose an absolute file path for the error log.".into());
    }
    if path.extension().is_none() {
        let _added = path.set_extension("txt");
    }
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
    {
        return Err("Choose a .txt file for the error log.".into());
    }
    atomic_create(&path, report.as_bytes()).map_err(|error| {
        if path.symlink_metadata().is_ok() {
            "File already exists. Choose a new name for the error log.".to_owned()
        } else {
            format!("Could not save error log. {error}")
        }
    })?;
    Ok(format!(
        "Saved {}",
        path.file_name().unwrap_or_default().to_string_lossy()
    ))
}

impl App {
    fn build_log(&mut self) -> Option<&mut Log> {
        self.operation_failure.as_mut()?.log.as_mut()
    }

    pub(super) fn copy_build_error(&mut self, window: &Window) {
        if let Some(log) = self.build_log() {
            log.notice = Some(
                window
                    .subsystem()
                    .clipboard()
                    .set_clipboard_text(&log.text)
                    .map(|()| "Error log copied.".to_owned())
                    .map_err(|error| format!("Could not copy log. {error}")),
            );
        }
    }

    pub(super) fn export_build_log(&mut self, window: &Window) {
        if self.dialog_open {
            return;
        }
        let sender = self.dialog_sender.clone();
        let Some(log) = self.build_log() else { return };
        let report = Arc::clone(&log.text);
        let result = show_save_file_dialog(
            &[DialogFileFilter {
                name: "Text file",
                pattern: "txt",
            }],
            Some("Places bake error.txt"),
            window,
            Box::new(move |selection, _filter| {
                let _sent = sender.send((DialogPurpose::BuildLog(Arc::clone(&report)), selection));
            }),
        );
        match result {
            Ok(()) => self.dialog_open = true,
            Err(error) => log.notice = Some(Err(format!("Save dialog failed. {error}"))),
        }
    }

    pub(in crate::editor) fn finish_build_log(
        &mut self,
        report: &Arc<str>,
        selection: Result<Vec<PathBuf>, DialogError>,
    ) {
        if let Some(log) = self.build_log() {
            log.save(report, selection);
        }
    }
}

#[cfg(test)]
#[path = "../tests/build_log.rs"]
mod tests;
