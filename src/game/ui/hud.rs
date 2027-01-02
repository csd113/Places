//! Gameplay overlays and input for paged guidance.

use super::{
    Vertex, add_rect, add_rect_rgba, add_ui_quad, draw_text, fit_text, menu, row_y, text_width,
    wrap_text,
};

/// Appends five small translucent white dots about the exact view centre.
/// Geometry only: target eligibility and all gameplay remain unchanged.
pub fn append_crosshair(vertices: &mut Vec<Vertex>, drawable: crate::engine::render::DrawableSize) {
    let [center_x, center_y] = drawable.view_center_in_ui();
    let uv = crate::engine::font::get_white_uv();
    for [dx, dy] in [[0.0, 0.0], [0.0, -2.5], [0.0, 2.5], [-2.5, 0.0], [2.5, 0.0]] {
        let center = [center_x + dx, center_y + dy, 0.0];
        for (radius, color) in [
            (0.62, [0.01, 0.015, 0.02, 0.28]),
            (0.45, [1.0, 1.0, 1.0, 0.4]),
        ] {
            for segment in 0..12_u16 {
                let first = f32::from(segment) * std::f32::consts::TAU / 12.0;
                let second = f32::from(segment.saturating_add(1)) * std::f32::consts::TAU / 12.0;
                for pos in [
                    center,
                    [
                        first.cos().mul_add(radius, center[0]),
                        first.sin().mul_add(radius, center[1]),
                        0.0,
                    ],
                    [
                        second.cos().mul_add(radius, center[0]),
                        second.sin().mul_add(radius, center[1]),
                        0.0,
                    ],
                ] {
                    vertices.push(Vertex {
                        pos,
                        color,
                        uv: [uv[0], uv[1]],
                        ..Vertex::UNLIT
                    });
                }
            }
        }
    }
}

/// Appends the committed hollow hand with the current binding inside the palm.
/// The caller owns target eligibility and gameplay visibility.
pub fn append_interaction_hint(vertices: &mut Vec<Vertex>, key: &str) {
    const PALM_CENTER: [f32; 2] = [240.0, 216.0];
    const INK: [f32; 3] = [0.96, 0.94, 0.88];
    const EDGE: [f32; 3] = [0.025, 0.03, 0.03];

    // A fixed square preserves the authored hand, even for long rebound names.
    // Sixteen reference pixels give approximately 30px of ink at 960x544.
    add_ui_quad(
        vertices,
        232.0,
        205.5,
        248.0,
        221.5,
        [1.0; 4],
        crate::engine::font::interaction_hand_uv(),
    );
    let label = fit_text(key, 128.0, 1.0);
    let scale = (7.0 / text_width(&label, 1.0).max(1.0)).min(0.5);
    let left = text_width(&label, scale).mul_add(-0.5, PALM_CENTER[0]);
    let top = scale.mul_add(-3.5, PALM_CENTER[1]);
    for [dx, dy] in [[-0.2, 0.0], [0.2, 0.0], [0.0, -0.2], [0.0, 0.2]] {
        draw_text(vertices, &label, left + dx, top + dy, scale, EDGE);
    }
    draw_text(vertices, &label, left, top, scale, INK);
}

/// A small modal run result using the ordinary game font and input conventions.
pub fn append_run_feedback(vertices: &mut Vec<Vertex>, won: bool, title: &str, detail: &str) {
    add_rect(
        vertices,
        -480.0,
        -272.0,
        960.0,
        544.0,
        [0.012, 0.016, 0.023],
    );
    let accent = if won {
        [0.65, 0.86, 0.73]
    } else {
        [0.9, 0.59, 0.5]
    };
    for (text, y, color) in [
        (title, 98.0, accent),
        ("ENTER - START AGAIN", 181.0, [0.8, 0.8, 0.8]),
        ("ESC - MENU", 204.0, [0.45, 0.48, 0.52]),
    ] {
        let fitted = fit_text(text, 432.0, 1.0);
        draw_text(
            vertices,
            &fitted,
            (480.0 - text_width(&fitted, 1.0)) * 0.5,
            y,
            1.0,
            color,
        );
    }
    for (index, line) in menu::wrap(detail, 54).iter().take(4).enumerate() {
        let y = f32::from(u8::try_from(index).unwrap_or(3)).mul_add(14.0, 127.0);
        draw_text(
            vertices,
            line,
            (480.0 - text_width(line, 1.0)) * 0.5,
            y,
            1.0,
            [0.72, 0.75, 0.78],
        );
    }
}

/// Dismissible opening instructions and optional contextual guidance.
pub fn append_guidance(vertices: &mut Vec<Vertex>, title: &str, lines: &[String]) {
    add_rect(
        vertices,
        -480.0,
        -272.0,
        960.0,
        544.0,
        [0.012, 0.016, 0.023],
    );
    let heading = fit_text(title, 432.0, 1.0);
    draw_text(vertices, &heading, 24.0, 53.0, 1.0, [0.75, 0.85, 0.8]);
    for (index, line) in lines.iter().take(6).enumerate() {
        let y = f32::from(u8::try_from(index).unwrap_or(6)).mul_add(18.0, 86.0);
        let fitted = fit_text(line, 432.0, 1.0);
        draw_text(vertices, &fitted, 24.0, y, 1.0, [0.76, 0.78, 0.8]);
    }
    draw_text(
        vertices,
        "ENTER / ESC - CONTINUE",
        24.0,
        223.0,
        1.0,
        [0.5, 0.58, 0.62],
    );
}

/// Word wraps authored guidance to the actual fixed-width panel. Long words
/// split safely at character boundaries; authored paragraph boundaries survive.
#[must_use]
pub fn wrap_guidance(lines: &[String]) -> Vec<String> {
    const WIDTH: usize = 54;
    let mut wrapped = Vec::new();
    for paragraph in lines.iter().flat_map(|line| line.split('\n')) {
        let mut row = String::new();
        for word in paragraph.split_whitespace() {
            if !row.is_empty()
                && row
                    .chars()
                    .count()
                    .saturating_add(1)
                    .saturating_add(word.chars().count())
                    > WIDTH
            {
                wrapped.push(std::mem::take(&mut row));
            }
            if !row.is_empty() {
                row.push(' ');
            }
            for character in word.chars() {
                if row.chars().count() >= WIDTH {
                    wrapped.push(std::mem::take(&mut row));
                }
                row.push(character);
            }
        }
        wrapped.push(row.trim_end().to_owned());
    }
    wrapped
}

/// Guidance keeps the established dismissal keys when wrapping creates pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuidanceNavigation {
    Dismiss,
    Page(usize),
    Ignored,
}
#[must_use]
pub fn guidance_navigation(
    key: sdl3::keyboard::Keycode,
    page: usize,
    rows: usize,
) -> GuidanceNavigation {
    use sdl3::keyboard::Keycode;
    if key == Keycode::Return || key == Keycode::Escape {
        GuidanceNavigation::Dismiss
    } else if key == Keycode::PageDown {
        GuidanceNavigation::Page(
            page.saturating_add(1)
                .min(rows.div_ceil(6).saturating_sub(1)),
        )
    } else if key == Keycode::PageUp {
        GuidanceNavigation::Page(page.saturating_sub(1))
    } else {
        GuidanceNavigation::Ignored
    }
}

/// Static Source-style transition card over the retained last gameplay image.
pub fn append_transition_loading(vertices: &mut Vec<Vertex>) {
    let label = "LOADING...";
    let width = text_width(label, 1.0);
    let left = (480.0 - width) * 0.5;
    add_rect_rgba(
        vertices,
        left - 7.0,
        125.0,
        left + width + 7.0,
        146.0,
        [0.08, 0.08, 0.07, 0.94],
    );
    draw_text(vertices, label, left, 132.0, 1.0, [0.85, 0.84, 0.75]);
}

/// Action feedback for the target under the crosshair.
pub fn append_interaction_prompt(vertices: &mut Vec<Vertex>, prompt: &str) {
    const MAX_WIDTH: f32 = 420.0;
    const SCALE: f32 = 0.875;
    let mut lines = wrap_text(prompt, MAX_WIDTH, SCALE);
    if lines.len() > 2 {
        lines = vec![fit_text(prompt, MAX_WIDTH, SCALE)];
    }
    let width = lines
        .iter()
        .map(|line| text_width(line, SCALE))
        .fold(0.0_f32, f32::max);
    let left = (480.0 - width) * 0.5;
    let plate_bottom = f32::from(u8::try_from(lines.len()).unwrap_or(1)).mul_add(9.0, 239.0);
    add_rect_rgba(
        vertices,
        left - 5.0,
        232.0,
        left + width + 5.0,
        plate_bottom,
        [0.06, 0.07, 0.075, 0.9],
    );
    for (line, text) in lines.iter().enumerate() {
        draw_text(
            vertices,
            text,
            (480.0 - text_width(text, SCALE)) * 0.5,
            row_y(line, 8.0, 235.0),
            SCALE,
            [0.88, 0.88, 0.82],
        );
    }
}
