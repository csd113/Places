//! One-shots for confirmed hand actions. Physics still owns subsequent impacts.

use crate::engine::audio::{AudioBus, AudioSystem, PerceptionOwner, PlayRequest, TimeDomain};
use crate::game::tools::StrikeContact;
use glam::Vec3;

#[derive(Clone, Copy)]
pub enum Handling {
    Grip,
    Material(&'static str),
    Touch,
    Release,
    Throw,
    Board,
    Tool,
    Flashlight,
    Swing,
    HardStrike,
    SoftStrike,
    Switch,
    LiftButton,
    Latch,
    Open,
    Close,
    Slide,
    Plate,
}

impl Handling {
    pub(crate) fn play(self, system: &mut AudioSystem, position: Option<Vec3>) {
        let (cue, gain, bus, time_domain) = match self {
            Self::Grip => ("hand_grip", 1.0, AudioBus::Prop, TimeDomain::Real),
            Self::Material(id) => (id, 0.7, AudioBus::Prop, TimeDomain::Real),
            Self::Touch => ("hand_grip", 0.68, AudioBus::Prop, TimeDomain::Real),
            Self::Release => ("hand_release", 1.0, AudioBus::Prop, TimeDomain::Real),
            Self::Throw => ("hand_throw", 1.0, AudioBus::Prop, TimeDomain::Real),
            Self::Board => ("impact_wood", 0.85, AudioBus::Prop, TimeDomain::World),
            Self::Tool => ("tool_handle", 1.0, AudioBus::Effects, TimeDomain::Real),
            Self::Flashlight => ("flashlight_click", 1.0, AudioBus::Effects, TimeDomain::Real),
            Self::Swing => ("hand_throw", 0.76, AudioBus::Effects, TimeDomain::World),
            Self::HardStrike => ("crowbar_contact", 1.0, AudioBus::Effects, TimeDomain::World),
            Self::SoftStrike => ("impact_soft", 0.92, AudioBus::Effects, TimeDomain::World),
            Self::Switch => ("switch_click", 0.8, AudioBus::Effects, TimeDomain::Real),
            Self::LiftButton => ("switch_click", 0.7, AudioBus::Effects, TimeDomain::World),
            Self::Latch => ("panel_latch", 1.0, AudioBus::Effects, TimeDomain::World),
            Self::Open => ("door_open", 1.0, AudioBus::Effects, TimeDomain::World),
            Self::Close => ("door_close", 1.0, AudioBus::Effects, TimeDomain::World),
            Self::Slide => ("door_slide", 1.0, AudioBus::Effects, TimeDomain::World),
            Self::Plate => ("impact_hard", 0.7, AudioBus::Effects, TimeDomain::World),
        };
        let _played = system.play(
            cue,
            PlayRequest {
                position,
                spatial: Some(position.is_some()),
                attenuation: matches!(self, Self::LiftButton).then_some([1.5, 12.0]),
                time_domain,
                gain,
                bus,
                perception: PerceptionOwner::Presentation,
                ..PlayRequest::default()
            },
        );
    }

    /// Native power controls and authored sound actions supply their own click.
    pub(crate) fn authored_switch(
        system: &mut AudioSystem,
        game: &crate::game::Game,
        index: usize,
        report: &crate::engine::entities::DispatchReport,
    ) {
        if !report.interaction_refused
            && !report.player_reset
            && report.lights_toggled == 0
            && report.sounds == 0
            && let Some(button) = game.interactables().get(index)
            && (Self::panel_lever(game, &button.id)
                || (report.actions_run > 0 && game.entities().is_wall_switch(index)))
        {
            Self::Switch.play(system, Some(button.anchor));
        }
    }

    fn panel_lever(game: &crate::game::Game, id: &str) -> bool {
        game.entities()
            .electrical_panels()
            .iter()
            .any(|panel| panel.id == id)
    }

    /// A guest's generic interaction has no audio reply. The host replicates
    /// lift motion separately. Shared lighting uses its own versioned reply.
    pub(crate) fn guest_press(system: &mut AudioSystem, game: &crate::game::Game, index: usize) {
        let Some(button) = game.interactables().get(index) else {
            return;
        };
        if button.id.starts_with("@elevator:") {
            Self::LiftButton.play(system, Some(button.anchor));
        } else if game.entities().is_wall_switch(index)
            || game.entities().is_light_switch_interaction(index)
            || Self::panel_lever(game, &button.id)
        {
            Self::Switch.play(system, Some(button.anchor));
        }
    }

    /// A physical button press, independent of the purchase result. Priced
    /// doors already report their own motion and have no switch to click.
    pub(crate) fn reward_switch(system: &mut AudioSystem, game: &crate::game::Game, index: usize) {
        if !game.player_is_dead()
            && !game.noclip_enabled()
            && let Some(button) = game.interactables().get(index)
            && button.door_index.is_none()
        {
            Self::Switch.play(system, Some(button.anchor));
        }
    }

    pub(crate) fn play_strike(system: &mut AudioSystem, contact: Option<StrikeContact>) {
        match contact {
            Some(StrikeContact::Rigid(point)) => Self::HardStrike.play(system, Some(point)),
            Some(StrikeContact::Soft(point)) => Self::SoftStrike.play(system, point),
            None => {}
        }
    }
}

/// Observe accepted fractions, including replicated motion. A stalled leaf
/// restarting in the same direction does not repeat the latch.
#[derive(Default)]
struct Motion {
    fraction: Option<f32>,
    opening: Option<bool>,
}

impl Motion {
    fn animated(
        &mut self,
        door: &crate::engine::animated_door::AnimatedDoor,
        system: &mut AudioSystem,
    ) {
        if !door
            .status()
            .progress
            .is_some_and(|value| self.changed(value))
        {
            return;
        }
        // A pressure plate may animate its cap over a fixed grounding box.
        let Some((leaf, pivots)) = door.moving_leaf().or_else(|| {
            door.colliders()
                .first()
                .filter(|base| base.height < 0.12)
                .map(|base| (base, false))
        }) else {
            return;
        };
        let centre = Vec3::new(
            leaf.dir_x.mul_add(leaf.width * 0.5, leaf.hinge_x),
            0.5_f32.mul_add(leaf.height, leaf.hinge_y),
            leaf.dir_z.mul_add(leaf.width * 0.5, leaf.hinge_z),
        );
        let sound = if leaf.height < 0.12 {
            Handling::Plate
        } else if leaf.height.max(leaf.width) < 1.0 {
            Handling::Latch
        } else if !pivots {
            Handling::Slide
        } else if self.opening == Some(true) {
            Handling::Open
        } else {
            Handling::Close
        };
        sound.play(system, Some(centre));
    }

    fn changed(&mut self, fraction: f32) -> bool {
        let Some(last) = self.fraction.replace(fraction) else {
            return false;
        };
        let opening = fraction > last;
        (fraction - last).abs() > 1.0e-6 && self.opening.replace(opening) != Some(opening)
    }
}

#[derive(Default)]
pub(super) struct Mechanisms(Vec<Motion>);

impl Mechanisms {
    pub(super) fn update(
        &mut self,
        world: &crate::engine::entities::EntityWorld,
        system: &mut AudioSystem,
    ) {
        let doors = world.animated_doors();
        let panels = world.electrical_panels();
        let lifts = world.elevators();
        // These three authored slices have fixed membership for a world.
        let count = doors
            .len()
            .saturating_add(panels.len())
            .saturating_add(lifts.len());
        if self.0.len() != count {
            self.0.clear();
            self.0.resize_with(count, Motion::default);
        }
        let mut states = self.0.iter_mut();
        for (door, state) in doors.iter().zip(&mut states) {
            state.animated(door, system);
        }
        for (panel, state) in panels.iter().zip(&mut states) {
            if state.changed(panel.opening()) {
                let [door, _] = panel.parts();
                Handling::Latch.play(system, Some(door.origin));
            }
        }
        for (lift, state) in lifts.iter().zip(states) {
            if state.changed(lift.opening) {
                let point =
                    lift.def
                        .point(0.0, lift.y + 1.0, crate::engine::elevator::CABIN_DOOR_Z);
                Handling::Slide.play(system, Some(point));
            }
        }
    }
}
