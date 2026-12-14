//! Current-pass feedback. A full track completes one counted pass, never the job.
use crate::engine::render::Vertex;

use super::{ACCENT, Action, Hit, INK, MUTED, PANEL, button, rect, text};
use crate::editor::App;

pub(super) fn draw(app: &App, vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    let Some(job) = &app.compile else {
        return;
    };
    // Keep feedback and cancellation visible above popups without blocking editing.
    rect(
        vertices,
        [
            0.0,
            272.0 - HEIGHT,
            480.0 + app.viewport.layout().right_offset(),
            HEIGHT,
        ],
        PANEL,
    );
    let elapsed = job.elapsed().as_secs();
    text(
        vertices,
        &format!("{}:{:02}  /  {}", elapsed / 60, elapsed % 60, job.scope()),
        5.0,
        235.0,
        INK,
        if app.popup.is_some() { 102 } else { 117 },
    );
    if app.popup.is_some() {
        button(
            vertices,
            hits,
            [421.0, 234.0, 53.0, 8.0],
            if job.cancelling() {
                "Stopping..."
            } else {
                "Cancel"
            },
            Action::Cancel,
            !job.cancelling(),
        );
    }
    location(app, job, vertices);
    let progress = job.progress();
    let stage = progress.map_or_else(
        || "Starting compiler / opening saved source".into(),
        |p| {
            format!(
                "{} / {} / {}",
                p.stage,
                if p.variant.is_empty() {
                    "shared"
                } else {
                    &p.variant
                },
                p.source
            )
        },
    );
    text(vertices, &stage, 5.0, 244.0, INK, 133);
    rect(vertices, [5.0, 254.0, 260.0, 5.0], [0.16, 0.22, 0.27, 1.0]);
    draw_bar(job, vertices, elapsed);
}

fn draw_bar(job: &crate::editor::process::CompileJob, vertices: &mut Vec<Vertex>, elapsed: u64) {
    let progress = job.progress();
    let measured_work = progress
        .and_then(|p| p.work.as_ref())
        .filter(|w| w.total > 0 && w.completed < w.total);
    let detail = if let Some(work) = measured_work {
        // Integer scaling keeps even maximum protocol counts bounded and avoids
        // lossy usize-to-float conversions. Only the final pixel width is f32.
        let completed = u128::try_from(work.completed.min(work.total)).unwrap_or(u128::MAX);
        let total = u128::try_from(work.total).unwrap_or(u128::MAX);
        let scaled = completed
            .saturating_mul(1000)
            .checked_div(total)
            .unwrap_or(0);
        let fraction = f32::from(u16::try_from(scaled).unwrap_or(1000)) / 1000.0;
        rect(vertices, [5.0, 254.0, 260.0 * fraction, 5.0], ACCENT);
        format!(
            "{}% of pass   {}/{} {}",
            scaled / 10,
            work.completed,
            work.total,
            work.unit
        )
    } else {
        // An animated segment explicitly conveys an unmeasured stage, not a
        // percentage, ETA, or a completed publication.
        let phase = (job.elapsed().as_secs_f32() * 0.7).fract();
        rect(
            vertices,
            [phase.mul_add(218.0, 5.0), 254.0, 42.0, 5.0],
            ACCENT,
        );
        progress
            .and_then(|p| p.work.as_ref())
            .filter(|w| w.total > 0)
            .map_or_else(
                || format!("Working   /   {elapsed}s elapsed"),
                |w| format!("{}/{} {}   /   pass done", w.total, w.total, w.unit),
            )
    };
    text(
        vertices,
        if job.cancelling() {
            "Cancelling safely / awaiting compiler"
        } else {
            &detail
        },
        273.0,
        254.0,
        MUTED,
        57,
    );
}

pub(super) const HEIGHT: f32 = 39.0;
const ACTIVE: [f32; 4] = [1.0, 0.76, 0.18, 1.0];

fn location(app: &App, job: &crate::editor::process::CompileJob, vertices: &mut Vec<Vertex>) {
    use crate::engine::progress::BakeStep;
    let (step, area) = if job.cancelling() {
        ("Stopping build", "Waiting for compiler".into())
    } else if let Some(live) = job.activity() {
        let step = match live.step {
            BakeStep::Direct => "Baking direct light",
            BakeStep::Reflected => "Baking reflected light",
            BakeStep::Filter => "Smoothing light",
            BakeStep::Water => "Checking water depth",
            BakeStep::ProbeActivation => "Checking probe positions",
            BakeStep::ProbeTrace => "Baking light probes",
        };
        let area = match app.document.as_ref() {
            Some(doc) if doc.matches_bake(&live.level, &live.hash) => area_label(live, doc),
            Some(doc) if doc.level_id() == live.level => "Saved version / map edited".into(),
            _ => format!("Level {}", live.level),
        };
        (step, area)
    } else if let Some(p) = job.progress() {
        unscoped(&p.stage)
    } else {
        ("Starting compiler", "Waiting for work".into())
    };
    let x = 5.0 + crate::game::ui::text_width(step, 0.5);
    text(vertices, step, 5.0, 263.0, INK, 40);
    // The editor font is ASCII only. Keep the separator out of the glyph run.
    rect(vertices, [x + 2.5, 265.5, 1.8, 1.8], MUTED);
    text(
        vertices,
        &area,
        x + 8.0,
        263.0,
        if job.activity().is_some() {
            ACTIVE
        } else {
            MUTED
        },
        100,
    );
}

fn unscoped(stage: &str) -> (&'static str, String) {
    let step = match stage {
        "compressing and publishing archive" => return ("Packing level", "Whole map".into()),
        "hashing records and validating manifest" => {
            return ("Checking level package", "Whole map".into());
        }
        "preparing geometry and lightmap layout" => {
            return ("Preparing lighting layout", "Whole map".into());
        }
        "base direct visibility" | "switched direct visibility" => "Preparing direct light",
        "choosing irradiance probe phase on GPU" => "Finding probe positions",
        "assembling switchable lightmap atlases" => "Packing lighting textures",
        "capturing reflection probes" | "encoding reflection probes" => "Preparing reflections",
        "preparing surface albedo on GPU" => "Reading surface colors",
        "checking current package integrity" => {
            return ("Checking saved build", "Whole map".into());
        }
        _ if stage.contains("reading and checking") || stage.starts_with("Checking ") => {
            "Checking lighting"
        }
        _ if stage.starts_with("Diffuse bounce") => "Preparing reflected light",
        _ if stage.contains("probe") => "Preparing light probes",
        _ if stage.contains("post tile") => "Preparing light smoothing",
        _ => "Preparing build",
    };
    (step, "Location unavailable".into())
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
