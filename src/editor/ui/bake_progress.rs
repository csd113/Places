//! One stage at a time. Only the compiler's terminal event can confirm publication.
use crate::editor::{App, process::CompileJob};
use crate::engine::render::Vertex;
use crate::map_compiler::events::Work;

use super::{ACCENT, Action, Hit, INK, LINE, MUTED, PANEL, button, dock, rect, text, text_px};

const ACTIVE: [f32; 4] = [1.0, 0.76, 0.18, 1.0];

pub(super) fn height(job: &CompileJob) -> f32 {
    let base = if job.details_open { 67.0 } else { 36.0 };
    if warning(job).is_some() {
        base + 10.0
    } else {
        base
    }
}

fn warning(job: &CompileJob) -> Option<&str> {
    job.diagnostics().lines().rev().find(|line| {
        line.starts_with("warning:")
            || line.starts_with("Warning:")
            || line.contains("device error:")
            || line.contains("GPU failure:")
    })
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
    if let Some(p) = job.progress() {
        if let Some(doc) = &app.document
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
        match p.variant.as_str() {
            "full" => label.push_str("  /  Full"),
            "static" => label.push_str("  /  Static"),
            "medium" => label.push_str("  /  Medium"),
            _ => {}
        }
    }
    text_px(v, &label, 5.0, y, MUTED, right - 5.0);
    if let Some(live) = job.activity()
        && let Some(doc) = &app.document
    {
        let area = if doc.matches_bake(&live.level, &live.hash) {
            area_label(live, doc)
        } else if doc.level_id() == live.level {
            "Saved version / map edited".into()
        } else {
            return;
        };
        let x = 13.0 + crate::game::ui::text_width(&label, 0.5);
        if right - x >= 28.0 {
            text_px(v, &area, x, y, ACTIVE, right - x);
        }
    }
}

fn details(job: &CompileJob, v: &mut Vec<Vertex>, y: f32) {
    let scope = job.lighting_selection().map_or_else(
        || job.scope().to_owned(),
        |selection| format!("{selection}    {}", job.scope()),
    );
    text(v, &scope, 5.0, y, MUTED, 117);
    if let Some(p) = job.progress() {
        let raw = format!("{}  /  {}  {}", p.source, p.variant, p.stage);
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
    let units = if work.unit == "receivers" {
        "surface points"
    } else {
        &work.unit
    };
    let count = format!(
        "Stage {}%   {} of {} {units}",
        scaled / 10,
        grouped(work.completed),
        grouped(work.total)
    );
    Some((fraction, count))
}

// Pass order lives in the stage field. Work counts are independent, and
// repeat for each lighting layer. Tiles and batches are never pass numbers.
fn stage_title(stage: &str) -> String {
    let checking = stage.strip_suffix(" / reading and checking lighting");
    let label = checking.unwrap_or(stage);
    if let Some(order) = label
        .strip_prefix("Diffuse bounce ")
        .or_else(|| label.strip_prefix("shared bounce "))
    {
        let action = if checking.is_some() {
            "Checking indirect light"
        } else {
            "Baking indirect light"
        };
        return ordinal(order).map_or_else(
            || action.to_owned(),
            |(n, m)| format!("{action}   Pass {n} of {m}"),
        );
    }
    if let Some(tile) = label.strip_prefix("RTX lightmap post tile ") {
        return ordinal(tile).map_or_else(
            || "Smoothing lightmaps".into(),
            |(n, m)| format!("Smoothing lightmaps   Tile {n} of {m}"),
        );
    }
    match stage {
        "base direct visibility" => "Baking direct light",
        "switched direct visibility" => "Baking switchable lights",
        "building base receivers" | "building switched receivers" => "Preparing lighting surfaces",
        "choosing irradiance probe phase on GPU"
        | "Preparing base probe activation"
        | "Preparing switched probe activation" => "Finding light probe positions",
        "Tracing base irradiance probes" | "solving irradiance probes" => "Baking light probes",
        "Tracing switched irradiance probes" => "Baking switchable light probes",
        "Checking base probe coverage" | "Checking switched probe coverage" => {
            "Checking light probes"
        }
        "Compressing base irradiance probes" | "Compressing switched irradiance probes" => {
            "Packing light probes"
        }
        "preparing geometry and lightmap layout" => "Preparing geometry and lighting",
        "resolving capture materials" => "Preparing materials for reflections",
        "preparing surface albedo on GPU" => "Reading surface colors",
        "preparing chart receiver water on GPU" => "Checking water depth",
        "testing wall-shadow chart density on GPU" => "Checking wall shadow detail",
        "assembling switchable lightmap atlases" => "Packing lighting textures",
        "initializing reflection capture device" | "uploading prepared reflection scene" => {
            "Preparing reflections"
        }
        "capturing reflection probes" => "Capturing reflections",
        "prefiltering and reading reflection faces" => "Filtering reflections",
        "encoding reflection probes" => "Packing reflections",
        "checking current package integrity" | "checking reusable prepared records" => {
            "Checking saved build"
        }
        "reusing verified geometry, lighting, probes and collision" => {
            "Reusing verified build data"
        }
        "encoding prepared records and Static circuit state" | "sharing prepared prop records" => {
            "Packing level data"
        }
        "hashing records and validating manifest" => "Checking level package",
        "compressing and publishing archive" | "Compressing and writing package" => {
            "Writing package"
        }
        "checking source snapshot and publishing project" => {
            "Checking sources and publishing project"
        }
        _ if stage.starts_with("Full ") => "Preparing lighting",
        _ if stage.contains("Final Build sibling for ") => "Checking saved level build",
        _ if stage.starts_with("streaming ") || stage.starts_with("spooled ") => {
            "Collecting level data"
        }
        _ if stage.starts_with("base bounce ") || stage.starts_with("switched bounce ") => {
            "Baking indirect light"
        }
        "" => "Waiting for compiler",
        _ => {
            let mut name = stage.to_owned();
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            return name;
        }
    }
    .into()
}

fn ordinal(order: &str) -> Option<(usize, usize)> {
    let (n, m) = order.split_once('/')?;
    let pair = (n.parse().ok()?, m.parse().ok()?);
    (pair.0 > 0 && pair.0 <= pair.1).then_some(pair)
}

fn area_label(
    live: &crate::map_compiler::activity::Activity,
    doc: &crate::editor::Document,
) -> String {
    let label = |i: usize| {
        let number = i.saturating_add(1);
        let Some(room) = doc.level().rooms.get(i) else {
            return "Unknown room".into();
        };
        let raw = doc.raw().get("rooms").and_then(|rooms| rooms.get(i));
        let name = ["name", "display_name"].into_iter().find_map(|key| {
            raw?.get(key)?
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.bytes().all(|c| (32..=126).contains(&c)))
        });
        name.map_or_else(
            || {
                if live.rooms.len() == 1 {
                    format!("Room {number} ({:.1} x {:.1} m)", room.width, room.depth)
                } else {
                    format!("Room {number}")
                }
            },
            |s| crate::game::ui::fit_text(s, 92.0, 0.5),
        )
    };
    let mut area = match live.rooms.as_slice() {
        [] => {
            return live.points.first().map_or_else(
                || "No mapped rows".into(),
                |[x, _, z]| format!("Mixed geometry near X {x:.1}, Z {z:.1} m"),
            );
        }
        [a] => label(*a),
        [a, b] => format!("{} and {}", label(*a), label(*b)),
        [a, b, rest @ ..] => format!("{}, {} +{} more", label(*a), label(*b), rest.len()),
    };
    if live.mixed {
        area.push_str(" + other surfaces");
    }
    if live.partial {
        area.push_str(" (sample)");
    }
    area
}

#[cfg(test)]
#[path = "../tests/bake_progress.rs"]
mod tests;
