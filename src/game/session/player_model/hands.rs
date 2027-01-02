//! Local and remote players share poses, never interaction authority. The
//! physics solver owns the prop and each client fits to its displayed replica.
use super::{Game, PLAYER_MODEL_ID, PlayerModel};
use crate::engine::{
    render::Renderer,
    scene::{GestureKind, HandGesture, HandTravel, LocomotionState, PlayerGrip, PlayerHands},
    tools::{ToolViewKind, ToolViewPose},
};
use crate::game::tools::EquippedTool;
use glam::{Mat3, Quat, Vec3};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum ToolPhase {
    Swing(f32),
    // A reload can begin during recoil. Send only the visible action and
    // empty-slide latch, never ammo counters or a firing decision.
    Pistol {
        cycle: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reload: Option<f32>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        locked: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandAction {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held: Option<PlayerGrip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gesture: Option<HandGesture>,
    #[serde(default)]
    travel: HandTravel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phase: Option<ToolPhase>,
}

impl HandAction {
    pub(crate) fn sample(
        game: &mut Game,
        held: Option<(u64, Quat)>,
        tool: EquippedTool,
        delta: f32,
    ) -> Self {
        if game.player_is_dead() {
            game.cancel_hand_gesture();
            return Self::default();
        }
        let travel = if let Some(index) = game.climbing.and_then(|i| u16::try_from(i).ok()) {
            HandTravel::Ladder(index)
        } else if game.water_exit.is_some() {
            HandTravel::Mantle
        } else if game.is_swimming() {
            HandTravel::Swim
        } else if game.locomotion_snapshot().state == LocomotionState::Airborne {
            HandTravel::Airborne
        } else {
            HandTravel::Free
        };
        let phase = match tool {
            EquippedTool::Crowbar if game.tool_progress() > 0.0 => {
                Some(ToolPhase::Swing(game.tool_progress()))
            }
            EquippedTool::Pistol => {
                let pistol = &game.tools.pistol;
                let cycle = pistol.cycle_progress();
                let reload = pistol.reload_progress();
                let locked = pistol.readout().loaded == 0;
                (cycle < 1.0 || reload.is_some() || locked).then_some(ToolPhase::Pistol {
                    cycle,
                    reload,
                    locked,
                })
            }
            EquippedTool::Holstered | EquippedTool::Crowbar => None,
        };
        Self {
            held: held.map(|(key, rotation)| PlayerGrip {
                key,
                // The solver looks down -Z. The mannequin faces +Z.
                aligned: Quat::from_xyzw(0.0, 1.0, 0.0, 0.0).mul_quat(rotation),
            }),
            gesture: game.hand_gesture(delta),
            travel,
            phase,
        }
    }

    pub(in crate::game) fn valid(self, tool: EquippedTool, eye: Vec3) -> bool {
        let phase = match (tool, self.phase) {
            (_, None) => true,
            (EquippedTool::Crowbar, Some(ToolPhase::Swing(value))) => (0.0..=1.0).contains(&value),
            (
                EquippedTool::Pistol,
                Some(ToolPhase::Pistol {
                    cycle,
                    reload,
                    locked: _,
                }),
            ) => {
                (0.0..=1.0).contains(&cycle)
                    && reload.is_none_or(|value| (0.0..=1.0).contains(&value))
            }
            _ => false,
        };
        phase
            && !matches!(self.travel, HandTravel::Ladder(index) if u64::from(index) >= crate::engine::level::MAX_LEVEL_LADDERS)
            && self.gesture.is_none_or(|gesture| {
                if gesture.kind.releases() || gesture.kind == GestureKind::Trigger {
                    return gesture.contact.is_none()
                        && (gesture.kind != GestureKind::Trigger || tool == EquippedTool::Pistol);
                }
                // Allow movement during the brief gesture, but never
                // feed an arbitrary world-space target to the animator.
                gesture
                    .contact
                    .is_some_and(|point| Vec3::from_array(point).distance_squared(eye) <= 8.0 * 8.0)
            })
            && self.held.is_none_or(|grip| {
                let first = crate::engine::physics::prop_fracture::authored_item_key(0);
                grip.aligned.is_normalized()
                    && (first..first.saturating_add(crate::engine::level::MAX_LEVEL_PROPS))
                        .contains(&grip.key)
            })
    }

    pub(crate) fn hides_tool(self) -> bool {
        self.held.is_some() || self.gesture.is_some_and(|gesture| gesture.kind.releases())
    }

    const fn pistol_phase(self) -> (f32, Option<f32>, bool) {
        match self.phase {
            Some(ToolPhase::Pistol {
                cycle,
                reload,
                locked,
            }) => (cycle, reload, locked),
            Some(ToolPhase::Swing(_)) | None => (1.0, None, false),
        }
    }

    pub(crate) fn presentation(
        self,
        tool: EquippedTool,
        eye: Vec3,
        direction: Vec3,
        game: &Game,
        local: bool,
    ) -> PlayerHands {
        let (cycle, reload, _) = self.pistol_phase();
        let mut trigger = 1.0 - cycle;
        if tool == EquippedTool::Pistol
            && let Some(gesture) = self.gesture
            && gesture.kind == GestureKind::Trigger
        {
            let progress = f32::from(gesture.progress) / 255.0;
            let pull = (progress / 0.3).min((1.0 - progress) / 0.7);
            trigger = trigger.max(pull);
        }
        PlayerHands {
            held: self.held,
            animated_bounds: None,
            local,
            eye,
            direction,
            gesture: self.gesture,
            travel: self.travel,
            ladder: if let HandTravel::Ladder(index) = self.travel {
                game.ladder_grips.get(usize::from(index)).copied()
            } else {
                None
            },
            tool: if local || self.hides_tool() {
                None
            } else {
                self.world_tool(tool, eye, direction)
            },
            reload,
            trigger,
            background_step: 0.0,
        }
    }

    // A world grip uses an anatomical reach independent of either client's FOV.
    // Both views use the same action clocks.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "unit look basis and normalized presentation clocks"
    )]
    fn world_tool(self, tool: EquippedTool, eye: Vec3, forward: Vec3) -> Option<ToolViewPose> {
        if tool == EquippedTool::Holstered {
            return None;
        }
        let right = forward.cross(Vec3::Y).try_normalize()?;
        let basis = Quat::from_mat3(&Mat3::from_cols(right, right.cross(forward), -forward));
        let (kind, local, rotation) = match tool {
            EquippedTool::Crowbar => {
                let swing = match self.phase {
                    Some(ToolPhase::Swing(t)) => crate::game::tools::swing_amount(t),
                    _ => 0.0,
                };
                (
                    ToolViewKind::Crowbar,
                    Vec3::new(
                        swing.mul_add(-0.14, 0.265),
                        swing.mul_add(0.10, -0.31),
                        swing.mul_add(-0.17, -0.39),
                    ),
                    Quat::from_euler(
                        glam::EulerRot::XYZ,
                        -0.24 - swing,
                        swing.mul_add(0.25, -0.38),
                        swing.mul_add(-0.35, -0.12),
                    ),
                )
            }
            EquippedTool::Pistol => {
                let (cycle, reload, locked) = self.pistol_phase();
                crate::game::session::pistol::presentation(cycle, reload, locked, None)
            }
            EquippedTool::Holstered => return None,
        };
        Some(ToolViewPose {
            kind,
            grip: eye + basis * local,
            rotation: basis * rotation,
            eye,
            arm_tint: [1.0; 3],
        })
    }
}

impl PlayerModel {
    pub(crate) fn pose_hands(
        &mut self,
        renderer: &mut Renderer,
        mut hands: PlayerHands,
        view: Option<ToolViewPose>,
    ) {
        self.view_tool = view.filter(|_| hands.local);
        if hands.local {
            hands.tool = self.view_tool;
        }
        if self.spawned {
            let _applied = renderer.set_player_hands(PLAYER_MODEL_ID, &hands);
        }
    }

    pub(crate) fn publish_tool(&self, renderer: &mut Renderer) -> Result<(), String> {
        let pose = self
            .view_tool
            .map(|base| renderer.player_tool_pose(PLAYER_MODEL_ID).unwrap_or(base));
        renderer.set_tool_view(pose)
    }
}
