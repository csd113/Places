//! Identical round labels and board prompts for local and replicated play.
use crate::engine::{
    entities::horde::{PurchaseNotice, RoundStatus},
    render::{DrawableSize, RenderCamera, Vertex},
};
use crate::game::{
    Game,
    session::zombie_horde::{RepairState, RepairTarget},
};

impl RepairTarget {
    pub(crate) fn append_outline(
        self,
        vertices: &mut Vec<Vertex>,
        camera: &RenderCamera,
        drawable: DrawableSize,
    ) {
        if self.state == RepairState::Ready {
            super::world_labels::append_authoring_box(
                vertices,
                self.bounds.min,
                self.bounds.max,
                true,
                camera,
                drawable,
            );
        }
    }

    pub(crate) fn prompt(self, key_binding: &str) -> String {
        match self.state {
            RepairState::Ready => format!("{key_binding}  Reinstall board"),
            RepairState::Outside => "Repair the window from inside".into(),
            RepairState::Obstructed => "Clear space at the board slot".into(),
            RepairState::Clamber => "Wait for the zombie to cross".into(),
        }
    }
}

pub(in crate::game) fn round_label(round: RoundStatus, points: u32) -> String {
    if round.defeated == round.total && !round.stalled {
        return format!(
            "ROUND {} CLEAR | INTERMISSION | {points} POINTS",
            round.number
        );
    }
    let state = if round.stalled { " | STALLED" } else { "" };
    format!(
        "ROUND {} | {}/{} DEFEATED{state} | {points} POINTS",
        round.number, round.defeated, round.total
    )
}

impl Game {
    pub(crate) fn horde_status_label(&self) -> Option<String> {
        let round = self.entities().horde_round()?;
        let points = self.entities().horde_player_points()?;
        Some(round_label(round, points))
    }

    pub(crate) fn horde_purchase_message(&self) -> Option<&'static str> {
        self.entities()
            .horde_purchase_notice()
            .map(PurchaseNotice::message)
    }
}

pub(in crate::game) fn append_hud(
    vertices: &mut Vec<Vertex>,
    round_status: Option<&str>,
    purchase_message: Option<&str>,
) {
    if let Some(status) = round_status {
        super::draw_text(vertices, status, 12.0, 12.0, 0.85, [1.0; 3]);
    }
    if let Some(message) = purchase_message {
        super::draw_text(vertices, message, 12.0, 25.0, 0.85, [1.0; 3]);
    }
}
