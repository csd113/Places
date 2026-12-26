//! One stage at a time. Only the compiler's terminal event can confirm publication.
use crate::editor::{App, process::CompileJob};
use crate::engine::render::Vertex;
use crate::map_compiler::events::Work;

use super::{ACCENT, Action, Hit, INK, LINE, MUTED, PANEL, button, dock, rect, text, text_px};

pub(super) fn height(job: &CompileJob) -> f32 {
    let base = if job.details_open { 67.0 } else { 36.0 };
    if warning(job).is_some() {
        base + 10.0
    } else {
        base
    }
}

fn warning(job: &CompileJob) -> Option<&str> {
    job.diagnostics()
        .lines()
        .rev()
        .find(|line| line.starts_with("warning:") || line.starts_with("Warning:"))
}

pub(super) fn draw(app: &App, vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    let Some(job) = &app.compile else { return };
    let height = height(job);
    let top = 272.0 - height;
    let width = 480.0 + app.viewport.layout().right_offset();
    rect(vertices, [0.0, top, width, height], PANEL);
    rect(vertices, [0.0, top, width, 0.5], LINE);

    let progress = job.progress();
    let title = if job.cancelling() {
        "Stopping safely".into()
    } else {
        progress.map_or_else(|| "Starting compiler".into(), |p| stage_title(&p.stage))
    };
    text(vertices, &title, 5.0, top + 5.0, INK, 64);
    let work = progress
        .and_then(|p| p.work.as_ref())
        .filter(|_| !job.cancelling());
    let measured = work.and_then(measure);
    let count = measured.as_ref().map_or("", |(_, label)| label.as_str());
    let count_x = (475.0 - crate::game::ui::text_width(count, 0.5)).max(239.0);
    context(app, job, vertices, top + 16.0, count_x - 6.0);

    let first = (vertices.len(), hits.len());
    let elapsed = job.elapsed().as_secs();
    text(
        vertices,
        &format!("Elapsed {}:{:02}", elapsed / 60, elapsed % 60),
        302.0,
        top + 5.0,
        MUTED,
        16,
    );
    text_px(
        vertices,
        count,
        count_x,
        top + 16.0,
        ACCENT,
        475.0 - count_x,
    );
    button(
        vertices,
        hits,
        [373.0, top + 2.5, 42.0, 12.0],
        if job.details_open { "Hide" } else { "Details" },
        Action::BuildDetails,
        true,
    );
    button(
        vertices,
        hits,
        [419.0, top + 2.5, 56.0, 12.0],
        if job.cancelling() {
            "Stopping..."
        } else {
            "Cancel build"
        },
        Action::Cancel,
        !job.cancelling(),
    );
    dock::anchor_right(
        app,
        vertices.get_mut(first.0..).unwrap_or_default(),
        hits.get_mut(first.1..).unwrap_or_default(),
    );

    let track = width - 10.0;
    let y = top + 27.0;
    rect(vertices, [5.0, y, track, 4.0], LINE);
    if let Some((fraction, _)) = measured {
        rect(vertices, [5.0, y, track * fraction, 4.0], ACCENT);
    } else {
        let phase = (job.elapsed().as_secs_f32() * 0.7).fract();
        rect(
            vertices,
            [phase.mul_add(track - 42.0, 5.0), y, 42.0, 4.0],
            ACCENT,
        );
    }
    if job.details_open {
        details(job, vertices, top + 35.0);
    }
    if let Some(message) = warning(job) {
        let warning = if job.details_open {
            message
        } else {
            "Compiler warning. Open Details to review."
        };
        text(vertices, warning, 5.0, 261.0, super::ERROR, 117);
    }
}

fn context(app: &App, job: &CompileJob, v: &mut Vec<Vertex>, y: f32, right: f32) {
    use crate::editor::operation_feedback::Kind;
    let kind = app.project_operation.as_ref().map_or(
        Kind::FinalBuild,
        crate::editor::projects::Operation::feedback_kind,
    );
    let mut label = if kind == Kind::Export {
        "Export"
    } else {
        kind.label()
    }
    .to_owned();
    if let Some(p) = job.progress()
        && let Some(doc) = &app.document
        && let Some((_, id)) = p.source.rsplit_once(" / ")
        && let Ok(member) = doc.manifest().level(Some(id))
    {
        let name = if member.display_name.trim().is_empty() {
            id
        } else {
            &member.display_name
        };
        label.push_str("  /  ");
        label.push_str(&crate::game::ui::fit_text(name, 92.0, 0.5));
    }
    text_px(v, &label, 5.0, y, MUTED, right - 5.0);
}

fn details(job: &CompileJob, v: &mut Vec<Vertex>, y: f32) {
    text(v, job.scope(), 5.0, y, MUTED, 117);
    if let Some(p) = job.progress() {
        let raw = format!("{}  /  {}", p.source, p.stage);
        text(v, &raw, 5.0, y + 10.0, INK, 117);
        let detail = p.work.as_ref().map_or_else(
            || "No work total reported".into(),
            |w| format!("{}/{} {}", w.completed, w.total, w.unit),
        );
        text(v, &detail, 5.0, y + 20.0, MUTED, 117);
    } else {
        text(
            v,
            "Waiting for the first compiler update",
            5.0,
            y + 10.0,
            MUTED,
            117,
        );
    }
}

fn grouped(n: usize) -> String {
    let mut s = n.to_string();
    for i in (1..s.len()).rev().skip(2).step_by(3) {
        s.insert(i, ',');
    }
    s
}

fn measure(work: &Work) -> Option<(f32, String)> {
    if work.total == 0 || work.completed > work.total || work.unit.trim().is_empty() {
        return None;
    }
    let scaled = u128::try_from(work.completed)
        .ok()?
        .checked_mul(1000)?
        .checked_div(u128::try_from(work.total).ok()?)?;
    let fraction = f32::from(u16::try_from(scaled).ok()?) / 1000.0;
    let units = &work.unit;
    let count = format!(
        "Stage {}%   {} of {} {units}",
        scaled / 10,
        grouped(work.completed),
        grouped(work.total)
    );
    Some((fraction, count))
}

fn stage_title(stage: &str) -> String {
    if stage.is_empty() {
        return "Waiting for compiler".into();
    }
    let mut name = stage.to_owned();
    if let Some(first) = name.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    name
}

#[cfg(test)]
#[path = "../tests/build_progress.rs"]
mod tests;
