//! Local multiplayer join and session status in the existing native menu.

use super::{
    ACCENT, LEFT, MUTED, MenuLayout, RIGHT, TEXT, draw_rows, draw_status, panel, row, small_line,
    wrap,
};
use crate::engine::render::Vertex;
use crate::game::AppState;
use crate::game::multiplayer::DownloadRetention;
use crate::game::ui::{
    JoinDialog, JoinStage, LocalHostStatus, UiState, add_rect, draw_text, row_y,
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
            panel(&mut vertices, "DOWNLOADING MAP", &offer.title, false);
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

pub(super) fn draw_session_status(vertices: &mut Vec<Vertex>, status: &LocalHostStatus) {
    match status {
        LocalHostStatus::Hosting(name) => draw_status(
            vertices,
            &format!("{} joined your map", name.as_str()),
            false,
        ),
        LocalHostStatus::Guest(name) => {
            draw_status(vertices, &format!("Connected to {}", name.as_str()), false);
        }
        LocalHostStatus::Joining => draw_status(vertices, "Waiting for the local host", false),
        LocalHostStatus::Stopped(message) | LocalHostStatus::Offline(message) => {
            draw_status(vertices, message, true);
        }
        LocalHostStatus::Closed | LocalHostStatus::Open => {}
    }
}

fn mb(bytes: u64) -> String {
    let whole = bytes / 1_000_000;
    let hundredths = (bytes % 1_000_000) / 10_000;
    format!("{whole}.{hundredths:02} MB")
}
