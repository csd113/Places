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
    JoinDialog, JoinStage, LocalHostStatus, UiState, add_rect, draw_text, fit_middle, fit_text,
    row_y, text_width, wrap_text,
};

pub(super) const fn pause_action(state: &LocalHostStatus) -> &'static str {
    match state {
        LocalHostStatus::Open | LocalHostStatus::Hosting(_) => "Close Local Multiplayer",
        LocalHostStatus::Joining | LocalHostStatus::Guest(_) => "Leave Local Multiplayer",
        LocalHostStatus::Closed | LocalHostStatus::Stopped(_) => "Open Map to Local Multiplayer",
    }
}

pub(super) const fn resume_action(_state: &LocalHostStatus) -> &'static str {
    "Resume"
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
                    format!("Save whole map? All linked levels, {}", mb(offer.bytes))
                }
                DownloadRetention::Session => {
                    format!("Download whole map? All linked levels, {}", mb(offer.bytes))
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

pub(super) fn draw_game(
    vertices: &mut Vec<Vertex>,
    bounds: MenuRect,
    game: &LocalGame,
    color: [f32; 3],
) {
    let left = bounds.left + 8.0;
    let title = wrap_text(&game.map, 322.0 - left, 0.725);
    for (line, text) in title.iter().take(2).enumerate() {
        draw_text(
            vertices,
            text,
            left,
            row_y(line, 7.0, bounds.top + 3.0),
            0.725,
            color,
        );
    }
    let host = fit_text(game.host.as_str(), 150.0, 0.75);
    let secondary_y = bounds.top + 19.0;
    draw_text(vertices, &host, left, secondary_y, 0.75, color);
    let computer = if game.computer.is_empty() {
        "Local computer"
    } else {
        &game.computer
    };
    let detail_left = left + text_width(&host, 0.75) + 11.0;
    let detail_width = (322.0 - detail_left).max(0.0);
    if detail_width >= 8.0 {
        let detail = fit_text(computer, detail_width, 0.75);
        draw_text(vertices, &detail, detail_left, secondary_y, 0.75, MUTED);
    }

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
        LocalHostStatus::Open => {
            draw_status(vertices, &format!("Open   Hold {key}: roster"), false);
        }
        LocalHostStatus::Hosting(name) | LocalHostStatus::Guest(name) => {
            let player = fit_middle(name.as_str(), 14);
            draw_status(
                vertices,
                &format!("Connected   {player}   Hold {key}: roster   T: chat"),
                false,
            );
        }
        LocalHostStatus::Joining => draw_status(vertices, "Waiting for the local host", false),
        LocalHostStatus::Stopped(message) => {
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

use super::{LOCAL_GAME_VISIBLE_ROWS, MenuRow, visible_offset};
use crate::game::multiplayer::lobby::{MAX_CHOICES, Phase};
use crate::game::ui::LobbyView;

pub fn lobby_icon_bounds(entry: &MenuRow) -> [f32; 4] {
    [entry.bounds.left + 6.0, entry.bounds.top + 2.0, 48.0, 27.0]
}

pub(super) fn lobby_layout(layout: &mut MenuLayout, ui: &UiState, view: &LobbyView) {
    let games = &ui.local_games;
    let total = view.count();
    let offset = visible_offset(
        games.scroll,
        games.selection,
        total,
        LOCAL_GAME_VISIBLE_ROWS,
    );
    for (position, index) in (offset..total).take(LOCAL_GAME_VISIBLE_ROWS).enumerate() {
        let mut entry = row(
            index,
            String::new(),
            String::new(),
            row_y(position, 35.0, 65.0),
            31.0,
        );
        match view {
            LobbyView::Picking {
                selected,
                checking,
                count: _,
            } => {
                if let Some(name) = ui.level_entries.get(index) {
                    entry.label.clone_from(name);
                }
                entry.enabled =
                    !checking && (selected.len() < MAX_CHOICES || selected.contains(&index));
            }
            LobbyView::Room {
                choices,
                state,
                host: _,
            } => {
                entry.bounds.right = 302.0;
                if let Some(choice) = choices.get(index) {
                    entry.label.clone_from(&choice.title);
                }
                entry.enabled = state
                    .as_ref()
                    .is_some_and(|s| matches!(s.phase, Phase::Voting(_)));
            }
        }
        layout.rows.push(entry);
    }
    if total > LOCAL_GAME_VISIBLE_ROWS {
        layout.scroll = Some((offset, LOCAL_GAME_VISIBLE_ROWS, total));
    }
    if view.primary() {
        let (label, enabled) = match view {
            LobbyView::Picking {
                selected,
                checking,
                count: _,
            } => ("Open lobby", !selected.is_empty() && !checking),
            LobbyView::Room {
                choices: _,
                state: _,
                host: _,
            } => ("Start voting", true),
        };
        let mut action = row(total, label.into(), String::new(), 212.0, 21.0);
        action.enabled = enabled;
        action.bounds.right = 239.0;
        layout.rows.push(action);
    }
    let label = match view {
        LobbyView::Picking {
            count: _,
            selected: _,
            checking: _,
        } => "Back",
        LobbyView::Room {
            host: true,
            choices: _,
            state: _,
        } => "Close lobby",
        LobbyView::Room {
            host: false,
            choices: _,
            state: _,
        } => "Leave lobby",
    };
    let mut leave = row(
        total.saturating_add(usize::from(view.primary())),
        label.into(),
        String::new(),
        212.0,
        21.0,
    );
    leave.bounds.left = 246.0;
    layout.rows.push(leave);
}

pub(super) fn draw_choice(
    vertices: &mut Vec<Vertex>,
    entry: &MenuRow,
    view: &LobbyView,
    color: [f32; 3],
) {
    let [left, top, width, height] = lobby_icon_bounds(entry);
    add_rect(
        vertices,
        left,
        top,
        left + width,
        top + height,
        [0.12, 0.14, 0.16],
    );
    draw_text(vertices, "P", left + 20.0, top + 10.0, 1.0, MUTED);
    let x = left + width + 7.0;
    let right = entry.bounds.right;
    let (mark, count) = match view {
        LobbyView::Picking {
            selected,
            count: _,
            checking: _,
        } => (
            if selected.contains(&entry.index) {
                "Added"
            } else {
                ""
            },
            None,
        ),
        LobbyView::Room {
            state,
            choices: _,
            host: _,
        } => {
            let Some(snapshot) = state else { return };
            let label = if snapshot.phase == Phase::Winner(entry.index) {
                "Winner"
            } else if snapshot.mine == Some(entry.index) {
                "Your vote"
            } else {
                ""
            };
            (label, snapshot.totals.get(entry.index))
        }
    };
    let space = right - x - if count.is_some() { 8.0 } else { 53.0 };
    let title = fit_text(&entry.label, space, 0.875);
    let ink = if mark.is_empty() { color } else { ACCENT };
    let y = if count.is_some() {
        top + 4.0
    } else {
        top + 10.0
    };
    draw_text(vertices, &title, x, y, 0.875, ink);
    if let Some(votes) = count {
        let label = if *votes == 1 {
            "1 vote".to_owned()
        } else {
            format!("{votes} votes")
        };
        draw_text(vertices, &label, x, top + 16.0, 0.75, TEXT);
        draw_text(vertices, mark, x + 56.0, top + 16.0, 0.75, ACCENT);
    } else {
        draw_text(vertices, mark, right - 44.0, top + 10.0, 0.875, ACCENT);
    }
}

pub(super) fn lobby_geometry(view: &LobbyView, layout: &MenuLayout, ui: &UiState) -> Vec<Vertex> {
    let mut vertices = Vec::new();
    match view {
        LobbyView::Picking {
            selected,
            checking,
            count,
        } => {
            let subtitle = if *checking {
                "Checking maps...".into()
            } else if *count == 0 {
                "Install a map in Explore to host a lobby.".into()
            } else {
                format!("Choose up to four maps.  {} selected", selected.len())
            };
            panel(&mut vertices, "HOST A LOBBY", &subtitle, false);
        }
        LobbyView::Room {
            choices,
            host,
            state,
        } => {
            let status = match state.as_ref().map(|s| s.phase) {
                Some(Phase::Waiting) if *host => "Waiting for players. Start when ready.".into(),
                Some(Phase::Waiting) => "Waiting for the host to start voting.".into(),
                Some(Phase::Voting(seconds)) => format!("Vote for a map   {seconds}s left"),
                Some(Phase::Winner(index)) => {
                    choices.get(index).map_or_else(String::new, |choice| {
                        format!("Winner  {}", fit_middle(&choice.title, 50))
                    })
                }
                None => "Joining lobby...".into(),
            };
            panel(&mut vertices, "LOCAL LOBBY", &status, false);
            if let Some(snapshot) = state {
                draw_text(&mut vertices, "PLAYERS", 315.0, 69.0, 0.875, MUTED);
                for (i, player) in snapshot.players.iter().enumerate() {
                    let y = row_y(i, 26.0, 84.0);
                    let name = fit_text(player, 127.0, 0.875);
                    let colour = if i == snapshot.me { ACCENT } else { TEXT };
                    draw_text(&mut vertices, &name, 315.0, y, 0.875, colour);
                    let tag = match (i == 0, i == snapshot.me) {
                        (true, true) => "Host / You",
                        (true, false) => "Host",
                        (false, true) => "You",
                        (false, false) => "",
                    };
                    draw_text(&mut vertices, tag, 315.0, y + 10.0, 0.75, MUTED);
                }
            }
        }
    }
    draw_rows(&mut vertices, layout, AppState::LocalGames, ui);
    let help = match view {
        LobbyView::Picking {
            count: _,
            selected: _,
            checking: _,
        } => "Click / Enter to add or remove a map",
        LobbyView::Room {
            state: Some(snapshot),
            choices: _,
            host: _,
        } if matches!(snapshot.phase, Phase::Voting(_)) => {
            "Click / Enter to vote or change your vote"
        }
        LobbyView::Room {
            choices: _,
            state: _,
            host: _,
        } => "Esc to leave",
    };
    small_line(&mut vertices, help, 245.0, MUTED);
    if ui.status_is_modal() {
        super::draw_error(&mut vertices, ui);
    }
    vertices
}
