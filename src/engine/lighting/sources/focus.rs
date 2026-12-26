//! A script may adjust only a light's contribution to water. Follow ordinary
//! switches on their next transition, retaining independent colour and power.
//! Neither a focus change nor an aperture expansion changes the circuit ID.

use super::{Emitter, LightId, LiveLight, Sources};
use crate::engine::level::LevelDef;

#[derive(Default)]
pub(super) struct Names {
    fixtures: Vec<String>,
    props: Vec<String>,
    globals: Vec<String>,
}

impl Names {
    pub(super) fn new(level: &LevelDef) -> Self {
        if level.water.is_empty() {
            return Self::default();
        }
        Self {
            fixtures: level.light_instance_ids(),
            props: level.prop_instance_ids(),
            globals: level
                .global_illuminators
                .iter()
                .map(|sun| sun.id.clone())
                .collect(),
        }
    }

    fn get(&self, light: LightId) -> Option<&str> {
        match light {
            LightId::Fixture { index, aperture: _ } => self.fixtures.get(index),
            LightId::Prop { index, source: _ } => self.props.get(index),
            LightId::Global(index) => self.globals.get(index),
            LightId::Beam(_) | LightId::Attachment(_) => None,
        }
        .map(String::as_str)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Focus {
    pub enabled: bool,
    pub intensity: f32,
    pub color: [f32; 3],
    pub share: f32,
}

impl LiveLight {
    pub fn focus_radiance(self) -> [f32; 3] {
        match self.emitter {
            Emitter::Spot(beam) => beam.color.map(|value| value * beam.intensity),
            Emitter::Attachment(_) => [0.0; 3],
            Emitter::Local(local) if !local.present => [0.0; 3],
            Emitter::Local(_) | Emitter::Global(_) if !self.focus.enabled => [0.0; 3],
            Emitter::Local(_) | Emitter::Global(_) => self
                .focus
                .color
                .map(|channel| channel * self.focus.intensity * self.focus.share),
        }
    }

    pub fn affects_water(self) -> bool {
        self.focus_radiance()
            .into_iter()
            .any(|channel| channel > 0.0)
    }
}

impl Sources {
    /// Same-level graphics rebuild only. The fixed prefix and global suffix
    /// keep their IDs. A beam or attached light between them is frame-owned.
    pub fn inherit_controls(&mut self, previous: &Self) {
        let fixed =
            |light: &&LiveLight| !matches!(light.id, LightId::Attachment(_) | LightId::Beam(_));
        let old = previous.lights.iter().filter(fixed);
        for (next, prior) in self.lights.iter_mut().zip(old) {
            if next.id != prior.id {
                continue;
            }
            next.focus = prior.focus;
            // The game replays switch states after publication. Preserve
            // power so a replay is a no-op for independent water overrides.
            if let (Emitter::Local(dst), Emitter::Local(src)) = (&mut next.emitter, &prior.emitter)
            {
                dst.source.enabled = src.source.enabled;
            }
        }
    }

    /// None rejects an invalid command. Some(false) is a valid no-op.
    pub fn set_focus(
        &mut self,
        id: &str,
        enabled: Option<bool>,
        intensity: Option<f32>,
        color: Option<[f32; 3]>,
    ) -> Option<bool> {
        if intensity.is_some_and(|value| !(0.0..=8.0).contains(&value))
            || color.is_some_and(|rgb| rgb.iter().any(|value| !(0.0..=1.0).contains(value)))
        {
            return None;
        }
        let mut found = false;
        let mut changed = false;
        for light in &mut self.lights {
            if self.names.get(light.id) != Some(id) {
                continue;
            }
            found = true;
            let before = light.focus_radiance();
            let state = &mut light.focus;
            state.enabled = enabled.unwrap_or(state.enabled);
            state.intensity = intensity.unwrap_or(state.intensity);
            state.color = color.unwrap_or(state.color);
            changed |= before.map(f32::to_bits) != light.focus_radiance().map(f32::to_bits);
        }
        found.then_some(changed)
    }
}
