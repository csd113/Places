//! In-editor test chrome and paged authored messages share the native renderer.
use super::{ACCENT, Action, Hit, INK, LINE, MUTED, PANEL, Paint, button, rect, text};
use crate::editor::{App, test_session::MessageView};

pub(super) fn draw(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) -> usize {
    if matches!(vertices, Paint::Draw(_)) {
        health_overlay(app, vertices);
        if let Some(status) = app.viewport.runtime_flashlight_status() {
            let y = app.viewport.layout().bottom_offset() + 214.0;
            text(vertices, status, 402.0, y, INK, 20);
        }
        if let Some(prompt) = app.viewport.runtime_encounter_prompt() {
            text(vertices, &prompt, 150.0, 205.0, INK, 100);
        }
        horde_overlay(app, vertices);
        text(vertices, "TEST MAP    F2 Wiring", 7.0, 7.0, ACCENT, 86);
        if let Some((page, lines)) = app.viewport.runtime_logic() {
            logic_overlay(vertices, page, &lines);
        }
    }
    let preparing = app.runtime_preparing();
    let right = app.viewport.layout().right_offset();
    button(
        vertices,
        hits,
        [371.0 + right, 5.0, 103.0, 13.0],
        if preparing {
            "Cancel test / Esc"
        } else {
            "Stop test / Esc"
        },
        if preparing {
            Action::Cancel
        } else {
            Action::Stop
        },
        true,
    );
    if matches!(vertices, Paint::HitsOnly) {
        return 0;
    }
    text(
        vertices,
        app.runtime_warning()
            .unwrap_or("Preparing a test with your unsaved edits."),
        7.0,
        21.0,
        [0.97, 0.80, 0.48, 1.0],
        132,
    );
    let dead = app
        .viewport
        .runtime_health()
        .is_some_and(|(health, settings)| settings.enabled && health.is_dead());
    let cinematic = app.viewport.runtime_cinematic();
    let footer = if dead {
        "Health depleted. Press Esc to return to editing."
    } else if cinematic {
        "Cinematic playing. Movement paused."
    } else {
        app.runtime_status()
            .filter(|status| !status.is_empty())
            .unwrap_or("F1 for a hint")
    };
    text(
        vertices,
        footer,
        7.0,
        258.0 + app.viewport.layout().bottom_offset(),
        INK,
        128,
    );
    let modal_start = vertices.mark();
    let message = app.runtime_message();
    if app.runtime_active() && message.is_none() && !cinematic && !dead {
        crosshair(vertices);
    }
    if let Some(view) = message {
        message_card(vertices, &view);
    } else if let Some((speaker, rows)) = app.viewport.runtime_subtitles() {
        subtitle_card(vertices, speaker, rows);
    }
    modal_start
}

fn logic_overlay(vertices: &mut Paint<'_>, requested: usize, lines: &[String]) {
    use crate::editor::test_session::LOGIC_ROWS as PAGE;
    let pages = lines.len().div_ceil(PAGE).max(1);
    let page = requested.min(pages.saturating_sub(1));
    let visible = lines.iter().skip(page.saturating_mul(PAGE)).take(PAGE);
    let count = f32::from(u16::try_from(visible.len()).unwrap_or_default());
    rect(
        vertices,
        [5.0, 34.0, 225.0, count.mul_add(11.0, 19.0)],
        [0.02, 0.05, 0.07, 0.86],
    );
    text(
        vertices,
        &format!(
            "WIRING  {} / {pages}    PgUp / PgDn    F2 Hide",
            page.saturating_add(1)
        ),
        10.0,
        39.0,
        ACCENT,
        60,
    );
    for (row, message) in (0_u16..).zip(visible) {
        let colour = if message.starts_with("[waiting]") || message.starts_with("[idle]") {
            MUTED
        } else if message.starts_with("[live]") || message.contains("  ON  ") {
            ACCENT
        } else {
            INK
        };
        super::text_px(
            vertices,
            message,
            10.0,
            f32::from(row).mul_add(11.0, 51.0),
            colour,
            214.0,
        );
    }
}

fn horde_overlay(app: &App, vertices: &mut Paint<'_>) {
    if let Some(status) = app.viewport.runtime_horde_status() {
        text(vertices, &status, 7.0, 35.0, INK, 100);
    }
    if let Some(prompt) = app.viewport.runtime_horde_reward_prompt() {
        text(vertices, prompt, 150.0, 219.0, INK, 65);
    }
    if let Some(message) = app.viewport.runtime_horde_purchase_message() {
        text(vertices, message, 7.0, 47.0, INK, 65);
    }
}

fn subtitle_card(vertices: &mut Paint<'_>, speaker: &str, rows: &[String]) {
    // The queue/layout contract is shared; glyph UVs belong to the editor atlas.
    let width = |value: &str| crate::game::ui::text_width(value, 0.5);
    let content_width = rows
        .iter()
        .map(|row| width(row))
        .fold(width(speaker), f32::max);
    let panel_width = (content_width + 20.0).max(112.0);
    let height = if rows.len() > 1 { 37.0 } else { 27.0 };
    let top = 244.0 - height;
    rect(
        vertices,
        [(480.0 - panel_width) * 0.5, top, panel_width, height],
        [0.012, 0.018, 0.023, 0.72],
    );
    text(
        vertices,
        speaker,
        (480.0 - width(speaker)) * 0.5,
        top + 5.0,
        [0.93, 0.83, 0.58, 1.0],
        128,
    );
    for (index, row) in rows.iter().enumerate() {
        let y = f32::from(u16::try_from(index).unwrap_or(0)).mul_add(10.0, top + 15.0);
        text(
            vertices,
            row,
            (480.0 - width(row)) * 0.5,
            y,
            [1.0, 0.97, 0.90, 1.0],
            128,
        );
    }
}

fn crosshair(vertices: &mut Paint<'_>) {
    // This suffix uses the centered modal transform at every window aspect.
    rect(vertices, [238.5, 135.75, 3.0, 0.5], INK);
    rect(vertices, [239.75, 134.5, 0.5, 3.0], INK);
}

fn message_card(vertices: &mut Paint<'_>, view: &MessageView<'_>) {
    // Only this appended geometry receives the centered modal transform.
    // The ordinary test chrome and Stop target keep their window anchors.
    rect(vertices, [0.0, 38.0, 480.0, 204.0], [0.0, 0.0, 0.0, 0.45]);
    rect(vertices, [112.0, 62.0, 256.0, 164.0], PANEL);
    text(vertices, view.title, 126.0, 75.0, ACCENT, 68);
    for (index, row) in view
        .rows
        .iter()
        .skip(view.page.saturating_mul(6))
        .take(6)
        .enumerate()
    {
        let top = f32::from(u16::try_from(index).unwrap_or(0)).mul_add(14.0, 93.0);
        // Rows are already wrapped by the runtime at 54 characters. The text
        // budget deliberately exceeds that width, retaining every authored row.
        text(vertices, row, 126.0, top, INK, 68);
    }
    rect(vertices, [126.0, 181.0, 228.0, 0.4], LINE);
    let pages = view.rows.len().div_ceil(6).max(1);
    text(
        vertices,
        &format!(
            "Page {} / {pages}   PgUp / PgDn",
            view.page.saturating_add(1)
        ),
        126.0,
        192.0,
        MUTED,
        68,
    );
    text(
        vertices,
        if view.completed {
            "Test complete / Esc returns to editing"
        } else {
            "Enter continues / Esc returns to editing"
        },
        126.0,
        207.0,
        INK,
        68,
    );
}

/// Share heart geometry, but use the editor atlas and footer-safe anchoring.
fn health_overlay(app: &App, vertices: &mut Paint<'_>) {
    let Some((health, settings)) = app.viewport.runtime_health() else {
        return;
    };
    let y_offset = app.viewport.layout().bottom_offset() - 28.0;
    if let Some(ammo) = app.viewport.runtime_pistol_ammo() {
        let (label, y) = crate::game::ui::pistol_ammo_label(ammo, &health, &settings);
        text(vertices, &label, 12.0, y + y_offset, INK, 50);
    }
    if !settings.shows_player_hud() {
        return;
    }
    if health.max_hp() > 40 {
        text(
            vertices,
            &format!("HP {} / {}", health.current_hp(), health.max_hp()),
            12.0,
            242.0 + y_offset,
            INK,
            50,
        );
        return;
    }
    let Paint::Draw(buffer) = vertices else {
        return;
    };
    let hearts = buffer.len();
    crate::game::ui::append_player_health(buffer, &health, &settings);
    let source = crate::engine::font::health_heart_uv();
    let destination = crate::engine::font::editor_health_heart_uv();
    for vertex in buffer.get_mut(hearts..).unwrap_or_default() {
        vertex.pos[1] += y_offset;
        vertex.uv[0] = ((vertex.uv[0] - source[0]) / (source[2] - source[0]))
            .mul_add(destination[2] - destination[0], destination[0]);
        vertex.uv[1] = ((vertex.uv[1] - source[1]) / (source[3] - source[1]))
            .mul_add(destination[3] - destination[1], destination[1]);
    }
}
