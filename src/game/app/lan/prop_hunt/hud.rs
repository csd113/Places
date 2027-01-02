//! A role and one objective, without a roster, target marker or spectator list.

use super::{FrameLoop, View};
use crate::game::{
    multiplayer::prop_hunt::{Feedback, Phase, Snapshot, Team},
    ui,
};

const INK: [f32; 3] = [0.97, 0.98, 1.0];
const ACCENT: [f32; 3] = [0.75, 0.93, 1.0];

impl FrameLoop<'_> {
    pub(in crate::game::app) fn append_prop_hunt_hud(&mut self) {
        let state = &self.multiplayer.hunt;
        let frame = state.frame;
        let elapsed = state.received.map_or(0, |at| {
            u32::try_from(at.elapsed().as_millis()).unwrap_or(u32::MAX)
        });
        let seconds = frame.remaining_ms.saturating_sub(elapsed).div_ceil(1000);
        let key = &self.settings.bindings.interact;
        let (title, objective) = if self.shared_role().is_none() {
            (
                "PROP HUNT",
                "Pause and select Open Map to Local Multiplayer.".into(),
            )
        } else if self.hunt_stalled() {
            ("PROP HUNT", "Waiting for the match clock...".into())
        } else {
            round_objective(&frame, seconds, key)
        };
        let heading = if matches!(frame.phase, Phase::Setup | Phase::Hunt) && !self.hunt_stalled() {
            format!(
                "{title}     {}:{:02}     Props left  {}",
                seconds / 60,
                seconds % 60,
                frame.surviving
            )
        } else {
            title.to_owned()
        };
        let message = match frame.feedback {
            Feedback::None => "",
            Feedback::Copied => "Disguise copied.",
            Feedback::Blocked => "Blocked. Pick an eligible prop with room to fit.",
            Feedback::MovementBlocked => "Movement blocked. Try a clearer route.",
            Feedback::Miss => "No Prop in reach.",
            Feedback::Found => "Prop found!",
        };
        let height = if message.is_empty() { 40.0 } else { 53.0 };
        ui::add_rect_rgba(
            self.ui_scratch,
            7.0,
            6.0,
            320.0,
            height,
            [0.025, 0.035, 0.055, 0.89],
        );
        ui::draw_text(self.ui_scratch, &heading, 13.0, 12.0, 0.86, ACCENT);
        ui::draw_text(self.ui_scratch, &objective, 13.0, 26.0, 0.7, INK);
        if !message.is_empty() {
            ui::draw_text(self.ui_scratch, message, 13.0, 39.0, 0.7, ACCENT);
        }
    }
}

fn round_objective(frame: &Snapshot, seconds: u32, key: &str) -> (&'static str, String) {
    match frame.phase {
        Phase::Waiting if frame.remaining_ms == 0 => {
            ("PROP HUNT", "Waiting for another player to join.".into())
        }
        Phase::Waiting => ("PROP HUNT", format!("Assigning teams in {seconds}s")),
        Phase::Reset => ("NEW ROUND", "Switching sides and resetting the map.".into()),
        Phase::Result(winners) => {
            let title = match winners {
                Team::Props => "PROPS WIN",
                Team::Hunters => "HUNTERS WIN",
            };
            let result = if let View::Finished { team } = frame.view {
                if team == winners {
                    "Your team won!"
                } else {
                    "Your team lost."
                }
            } else {
                "Round complete."
            };
            (title, format!("{result} New round in {seconds}s"))
        }
        Phase::Setup | Phase::Hunt => match frame.view {
            View::Player {
                team: Team::Hunters,
                body: _,
                pitch: _,
                correction: _,
            } if frame.phase == Phase::Setup => {
                ("HUNTER  /  SETUP", "Stay here while the Props hide.".into())
            }
            View::Player {
                team: Team::Hunters,
                body: _,
                pitch: _,
                correction: _,
            } => (
                "HUNTER  /  HUNT",
                format!("Find all Props. Aim and press {key} to tag within 4 m."),
            ),
            View::Player {
                team: Team::Props,
                body: _,
                pitch: _,
                correction: _,
            } => {
                let title = if frame.phase == Phase::Setup {
                    "PROP  /  HEAD START"
                } else {
                    "PROP  /  SURVIVE"
                };
                (
                    title,
                    format!("Aim and press {key} to copy a prop (2.2 m). Hide!"),
                )
            }
            View::Following {
                eye: _,
                yaw: _,
                pitch: _,
            } => (
                "FOUND  /  SPECTATING",
                "Following a living Hunter until the round ends.".into(),
            ),
            View::Waiting | View::Finished { team: _ } => {
                ("PROP HUNT", "Waiting for the next round.".into())
            }
        },
    }
}
