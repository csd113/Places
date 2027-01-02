//! Finger timing for the existing R2 action clips. The body keys own the
//! trajectory, root motion and contact events. In these authored actions the
//! working wrist is usually hand.R, independently of the player's view.
use super::{CharacterAnimator, HandRig, Request, ease};

fn window(t: f32, start: f32, closed: f32, release: f32, end: f32) -> f32 {
    ease((t - start) / (closed - start)) * ease((end - t) / (end - release))
}

impl HandRig {
    pub(super) fn authored(&self, animator: &CharacterAnimator) -> Option<[Request; 2]> {
        let cue = animator.cue.as_ref()?;
        let (name, _) = animator.named.get(cue.clip)?;
        let source = animator.clips.as_ref()?.clips.get(cue.clip)?;
        let t = if source.duration > 0.0 {
            (cue.time / source.duration).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let fingers = Request::fingers;
        let rest = |side| self.rest(animator.clock, side);
        let working = |pose| [rest(-1.0), pose];
        let pair = match name.as_str() {
            "carry_idle" | "carry_walk" => [fingers(self.lift, 1.0); 2],
            "carry_idle_one_hand" | "carry_walk_one_hand" => working(fingers(self.cup, 1.0)),
            "pick_up_floor" => [fingers(self.lift, ease((t - 0.40) / 0.09)); 2],
            "pick_up_tabletop" => [fingers(self.lift, ease((t - 0.36) / 0.10)); 2],
            "set_down_floor" => [fingers(self.lift, ease((0.69 - t) / 0.08)); 2],
            "set_down_tabletop" => [fingers(self.lift, ease((0.655 - t) / 0.085)); 2],
            "door_open_push" | "door_open_pull" | "door_close_push" | "door_close_pull" => {
                working(fingers(self.handle, window(t, 0.20, 0.275, 0.785, 0.835)))
            }
            "reach_floor" | "reach_surface" => {
                working(fingers(self.cup, 0.43 * window(t, 0.12, 0.39, 0.60, 0.93)))
            }
            "hand_over" => working(fingers(self.offer, t)),
            "drop" => working(fingers(self.offer, ease((t - 0.25) / 0.45))),
            "throw" => working(fingers(self.toss, t)),
            "press_button" => working(fingers(self.press, window(t, 0.12, 0.31, 0.73, 0.90))),
            "pull_lever" => working(fingers(self.handle, window(t, 0.21, 0.31, 0.69, 0.8))),
            "operate_machine" => [
                fingers(self.handle, window(t, 0.17, 0.30, 0.73, 0.86)),
                fingers(self.press, window(t, 0.24, 0.43, 0.67, 0.83)),
            ],
            "lean_on_counter" => [fingers(self.brace, window(t, 0.13, 0.30, 0.74, 0.89)); 2],
            "stock_shelf" => [fingers(self.lift, window(t, 0.19, 0.30, 0.68, 0.78)); 2],
            "crowbar_idle" | "crowbar_walk" | "crowbar_run" | "crowbar_swing" => {
                working(fingers(self.handle, 1.0))
            }
            "pistol_idle" | "pistol_walk" => working(fingers(self.trigger, 0.0)),
            "wave" => working(fingers(self.wave, t)),
            "waving_both_arms" => [
                fingers(self.wave, (t - 0.02).max(0.0)),
                fingers(self.wave, t),
            ],
            "point" => working(fingers(self.point, t)),
            "beckon" => working(fingers(self.beckon, t)),
            "shrug" | "seated_lean_forward" => {
                [fingers(self.brace, window(t, 0.14, 0.35, 0.65, 0.86)).strength(0.66); 2]
            }
            "talk" => [
                fingers(self.brace, window(t, 0.42, 0.68, 0.73, 0.87)).strength(0.65),
                fingers(self.brace, window(t, 0.12, 0.35, 0.42, 0.60)).strength(0.75),
            ],
            "seated_talk" => {
                working(fingers(self.brace, window(t, 0.20, 0.4, 0.62, 0.8)).strength(0.65))
            }
            "pose_arms_up" => [fingers(self.brace, 1.0); 2],
            "pose_arms_forward" | "run_arms_forward" => [fingers(self.round, 0.64); 2],
            "zombie_window_clamber" => [
                fingers(self.brace, window(t, 0.13, 0.18, 0.5, 0.58)),
                fingers(self.brace, window(t, 0.17, 0.22, 0.456, 0.51)),
            ],
            "jump" | "regain_balance" => {
                [fingers(self.brace, window(t, 0.11, 0.24, 0.60, 0.78)); 2]
            }
            "land" => [fingers(self.brace, ease((0.52 - t) / 0.17)); 2],
            _ => [rest(-1.0), rest(1.0)],
        };
        Some(pair)
    }
}
