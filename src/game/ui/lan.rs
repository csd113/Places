//! Local multiplayer join and session status in the existing native menu.

use super::{
    ACCENT, LEFT, MUTED, MenuLayout, MenuRect, RIGHT, TEXT, draw_rows, draw_status, panel, row,
    small_line, wrap,
};
use crate::engine::render::Vertex;
use crate::game::AppState;
use crate::game::multiplayer::{DownloadRetention, LocalGame};
use crate::game::settings::KeyBindings;
use crate::game::ui::{
    JoinDialog, JoinStage, LocalHostStatus, UiState, add_rect, draw_text, fit_middle, row_y,
    text_width,
};

pub(super) const fn pause_action(state: &LocalHostStatus) -> &'static str {
    match state {
        LocalHostStatus::Open | LocalHostStatus::Hosting(_) => "Close Local Multiplayer",
        LocalHostStatus::Joining | LocalHostStatus::Guest(_) => "Leave Local Multiplayer",
        LocalHostStatus::Closed | LocalHostStatus::Stopped(_) | LocalHostStatus::Offline(_) => {
            "Open Map to Local Multiplayer"
        }
    }
}

pub(super) const fn resume_action(state: &LocalHostStatus) -> &'static str {
    if matches!(state, LocalHostStatus::Offline(_)) {
        "Resume Offline"
    } else {
        "Resume"
    }
}

pub(super) fn dialog_layout(layout: &mut MenuLayout, join: &JoinDialog) {
    if join.can_download() {
        layout.rows.push(row(
            0,
            "Download and join".into(),
            String::new(),
            139.0,
            22.0,
        ));
    }
    layout
        .rows
        .push(row(1, "Cancel".into(), String::new(), 166.0, 22.0));
}

pub(super) fn dialog_geometry(
    dialog: &JoinDialog,
    layout: &MenuLayout,
    ui: &UiState,
) -> Vec<Vertex> {
    let mut vertices = Vec::new();
    match &dialog.stage {
        JoinStage::Contacting => panel(
            &mut vertices,
            "JOIN LOCAL GAME",
            "Contacting the host and checking installed maps...",
            false,
        ),
        JoinStage::Consent { offer, retention } => {
            let detail = match retention {
                DownloadRetention::Keep => {
                    format!("Save {} in your Places Levels folder?", mb(offer.bytes))
                }
                DownloadRetention::Session => {
                    format!("Download {} for this session?", mb(offer.bytes))
                }
            };
            panel(&mut vertices, "DOWNLOAD MAP?", &detail, false);
            for (index, line) in wrap(&offer.title, 56).iter().take(3).enumerate() {
                small_line(&mut vertices, line, row_y(index, 13.0, 77.0), TEXT);
            }
        }
        JoinStage::Downloading { offer, received } => {
            panel(
                &mut vertices,
                "DOWNLOADING MAP",
                &fit_middle(&offer.title, 58),
                false,
            );
            let text = format!("{} received / {} total", mb(*received), mb(offer.bytes));
            draw_text(&mut vertices, &text, LEFT, 84.0, 1.0, TEXT);
            let per_mille = received
                .saturating_mul(1000)
                .checked_div(offer.bytes)
                .unwrap_or(0)
                .min(1000);
            let fraction = f32::from(u16::try_from(per_mille).unwrap_or(0)) / 1000.0;
            add_rect(&mut vertices, LEFT, 106.0, RIGHT, 112.0, [0.25, 0.24, 0.19]);
            add_rect(
                &mut vertices,
                LEFT,
                106.0,
                fraction.mul_add(RIGHT - LEFT, LEFT),
                112.0,
                ACCENT,
            );
        }
        JoinStage::Verifying => panel(
            &mut vertices,
            "VERIFYING MAP",
            "Checking the received package before joining...",
            false,
        ),
        JoinStage::AwaitingHost => panel(
            &mut vertices,
            "JOIN LOCAL GAME",
            "Waiting for the host to confirm...",
            false,
        ),
    }
    draw_rows(&mut vertices, layout, AppState::LocalGames, ui);
    small_line(
        &mut vertices,
        "Click / Enter: select   Esc: cancel",
        250.0,
        MUTED,
    );
    vertices
}

pub(super) fn draw_game(
    vertices: &mut Vec<Vertex>,
    bounds: MenuRect,
    game: &LocalGame,
    color: [f32; 3],
) {
    let left = bounds.left + 8.0;
    let title = fit_middle(&game.map, 40);
    draw_text(vertices, &title, left, bounds.top + 4.0, 0.875, color);
    let host = game.host.as_str();
    let secondary_y = bounds.top + 16.0;
    draw_text(vertices, host, left, secondary_y, 0.75, color);
    let computer = if game.computer.is_empty() {
        "Local computer"
    } else {
        &game.computer
    };
    let remaining = 44usize.saturating_sub(host.len());
    let detail = fit_middle(computer, remaining);
    draw_text(
        vertices,
        &detail,
        left + text_width(host, 0.75) + 11.0,
        secondary_y,
        0.75,
        MUTED,
    );

    draw_text(
        vertices,
        game.availability.label(),
        329.0,
        bounds.top + 4.0,
        0.75,
        color,
    );
    if game.here == Some(1) {
        draw_text(vertices, "1 here", 329.0, secondary_y, 0.7, MUTED);
    }
    draw_latency(vertices, game.latency_ms, secondary_y);
}

fn draw_latency(vertices: &mut Vec<Vertex>, latency: Option<u16>, y: f32) {
    let Some(ms) = latency else {
        draw_text(vertices, "-- ms", RIGHT - 36.0, y, 0.7, MUTED);
        return;
    };
    let label = if ms == 0 {
        "<1 ms".into()
    } else {
        format!("{ms} ms")
    };
    let left = RIGHT - text_width(&label, 0.7) - 8.0;
    let bars = match ms {
        0..=35 => 3,
        36..=90 => 2,
        _ => 1,
    };
    for (step, height) in [2.0_f32, 3.5, 5.0].into_iter().enumerate() {
        let step_offset = f32::from(u8::try_from(step).unwrap_or_default());
        let x = step_offset.mul_add(3.0, left - 13.0);
        add_rect(
            vertices,
            x,
            y + 6.0 - height,
            x + 2.0,
            y + 6.0,
            if step < bars {
                MUTED
            } else {
                [0.26, 0.25, 0.21]
            },
        );
    }
    draw_text(vertices, &label, left, y, 0.7, MUTED);
}

pub(super) fn draw_session_status(
    vertices: &mut Vec<Vertex>,
    status: &LocalHostStatus,
    bindings: &KeyBindings,
) {
    let key = crate::game::multiplayer::roster_key(bindings).1;
    match status {
        LocalHostStatus::Open => draw_status(
            vertices,
            &format!("1/2 players   Hold {key}: roster"),
            false,
        ),
        LocalHostStatus::Hosting(name) | LocalHostStatus::Guest(name) => {
            let player = fit_middle(name.as_str(), 14);
            draw_status(
                vertices,
                &format!("2/2   {player}   Hold {key}: roster   T: chat"),
                false,
            );
        }
        LocalHostStatus::Joining => draw_status(vertices, "Waiting for the local host", false),
        LocalHostStatus::Stopped(message) | LocalHostStatus::Offline(message) => {
            draw_status(vertices, message, true);
        }
        LocalHostStatus::Closed => {}
    }
}

fn mb(bytes: u64) -> String {
    let whole = bytes / 1_000_000;
    let hundredths = (bytes % 1_000_000) / 10_000;
    format!("{whole}.{hundredths:02} MB")
}
