//! Gameplay policy over the reusable mixer. Cue selection never reaches SDL.

use glam::Vec3;

mod guest_delivery;

use super::FrameLoop;
use crate::engine::audio::{
    AudioBus, AudioSettings, AudioSystem, Listener, PlayRequest, SourceId, TimeDomain,
};

use crate::game::session::audio::{Capture, HVAC_CUE, WorldAudio, prop_cue};
use crate::game::settings::AudioVolume;

/// Static geometry, environment emitters and validated samples belong to
/// exactly one prepared visit. The active stream never leaves the owner.
pub(super) struct Playback {
    scene: crate::engine::audio::acoustics::AcousticScene,
    recordings: crate::engine::audio::RecordingPlan,
    world: WorldAudio,
}

impl Playback {
    pub(super) fn prepare(
        loaded: &crate::engine::loader::LoadedLevel,
        recordings: crate::engine::audio::RecordingPlan,
    ) -> Result<Box<Self>, String> {
        crate::engine::resources::checkpoint()?;
        let mut world = WorldAudio::default();
        world.prepare(&loaded.level, &loaded.catalog, &[]);
        crate::engine::resources::checkpoint()?;
        let scene = crate::engine::audio::acoustics::AcousticScene::for_playback(
            &loaded.level,
            loaded.catalog.assets(),
        );
        if !recordings.matches(&scene) {
            return Err("The prepared visit changed its room or water recordings".into());
        }
        crate::engine::resources::checkpoint()?;
        Ok(Box::new(Self {
            scene,
            recordings,
            world,
        }))
    }
}

pub(super) struct Audio {
    pub(super) pending: Option<Box<Playback>>,
    pub system: AudioSystem,
    world: WorldAudio,
    world_reset: u64,
    guest_fence: crate::engine::tall_guest::audio_fence::Fence,
    guest_delivery: guest_delivery::Delivery,
    capture: Option<Capture>,
}

impl Audio {
    pub fn new(
        prepared: Result<crate::engine::audio::PreparedAudio, String>,
        sdl: &sdl3::Sdl,
    ) -> Self {
        Self {
            system: AudioSystem::from_prepared(prepared, sdl),
            pending: None,
            world: WorldAudio::default(),
            world_reset: 0,
            guest_fence: crate::engine::tall_guest::audio_fence::Fence::default(),
            guest_delivery: guest_delivery::Delivery::new(),
            capture: Capture::new(),
        }
    }

    pub fn clear_world(&mut self) {
        let _work = crate::engine::perf::workload::span("audio_clear", 1);
        self.pending = None;
        self.system.clear_world();
        self.guest_fence.clear();
        self.guest_delivery = guest_delivery::Delivery::new();
        self.world = WorldAudio::default();
        self.world_reset = 0;
    }

    pub fn light_toggles(&mut self, toggles: &[(usize, bool)]) {
        self.world.light_toggles(toggles);
    }

    pub(super) fn play_pistol(
        &mut self,
        cue: crate::game::session::pistol::Cue,
        position: Option<Vec3>,
    ) -> bool {
        self.world.play_pistol(&mut self.system, cue, position)
    }

    pub(super) fn stop_authored(&mut self, source: SourceId) {
        self.world.stop_authored(&mut self.system, source);
    }

    pub fn finish(&mut self) {
        self.capture_output();
        self.capture = None;
        self.system.unload();
    }

    fn capture_output(&mut self) {
        if let Some(capture) = &mut self.capture {
            capture.drain(&mut self.system);
        }
    }
}

impl FrameLoop<'_> {
    pub(super) const fn reset_movement_audio(&mut self) {
        self.audio.world.reset_movement();
    }

    pub(super) const fn scripted_audio(&mut self, change: &super::actions::AudioAction) {
        self.settings.set_spatial_audio(if change.headphones {
            crate::engine::audio::SpatialMode::Headphones
        } else {
            crate::engine::audio::SpatialMode::Speakers
        });
        let _master_changed = self
            .settings
            .set_audio_volume(AudioVolume::Master, change.master);
        let _mute_changed = self.settings.set_muted(change.muted);
    }
    pub(super) fn update_audio_mix(&mut self) {
        // A published cinematic eye owns presentation, never AI/body sensing.
        // Ordinary /become modes retain the existing physical-player ears.
        let (position, forward) = self.listener_pose();
        self.audio.system.update(
            Listener {
                position,
                forward,
                up: self.frame_camera().up,
            },
            // A network world can keep simulating behind the local pause menu.
            // Presentation, including the score clock, follows the local player.
            !self.gameplay_active() || self.prop_hunt_concealed(),
            self.items.world.simulation_state().time_scale,
            AudioSettings {
                spatial_mode: self.settings.spatial_audio,
                master_volume: self.settings.master_volume,
                effects_volume: self.settings.effects_volume,
                ambient_volume: self.settings.ambient_volume,
                prop_sound_volume: self.settings.prop_sound_volume,
                music_volume: self.settings.music_volume,
                muted: self.settings.muted || self.prop_hunt_concealed(),
            },
        );
    }

    pub(super) fn reconcile_audio_reset(&mut self) -> bool {
        if self.audio.world_reset != self.game.world_reset_count() {
            // Only a reset within the installed visit reaches this path.
            // A world replacement explicitly retires the old scene at commit.
            self.audio.guest_fence.clear();
            self.audio.guest_delivery = guest_delivery::Delivery::new();
            self.audio
                .world
                .restart_playback(&mut self.audio.system, self.game);
            self.audio.world_reset = self.game.world_reset_count();
            return true;
        }
        false
    }

    fn play_player_footstep(&mut self) {
        if let Some(step) =
            self.audio
                .world
                .footstep(self.game, &self.items.world, &mut self.audio.system)
        {
            let request = step.request();
            let played = self.audio.system.play(step.cue, request);
            if self.bench.enabled() {
                self.trace.record(
                    "player_footstep",
                    self.load_generation,
                    &serde_json::json!({
                        "cue":step.cue,"origin":step.origin.to_array(),"stance":step.movement,"serial":step.serial,
                        "radius":step.movement.radius(),"gain":request.gain,"played":played,
                        "sim_time":self.game.entities().sim_time(),
                    })
                    .to_string(),
                );
            }
        }
    }

    fn update_guest_audio(&mut self) {
        let audio = &mut self.audio.system;
        let entities = self.game.entities_mut();
        let sounds = self
            .audio
            .guest_delivery
            .apply(entities.take_guest_sounds());
        for (key, sound) in sounds {
            if !self
                .audio
                .guest_fence
                .admit(key, entities.guest_audio_epoch(&sound.owner), &sound)
            {
                continue;
            }
            let source = SourceId(key);
            if sound.stop {
                audio.stop_source_with_fade(source, 0.12);
            } else if sound.update && audio.source_playing(source, &sound.cue) {
                audio.set_source_position(source, sound.position);
                if let Some(direction) = sound.forward {
                    audio.set_source_direction(source, direction);
                }
            } else {
                let _played = audio.play(
                    &sound.cue,
                    PlayRequest {
                        source: sound.forward.map(|_| source),
                        position: Some(sound.position),
                        direction: sound.forward,
                        spatial: Some(true),
                        looping: Some(sound.looping),
                        gain: sound.gain,
                        cursor_seconds: sound.cursor,
                        replacement_fade: 0.12,
                        perception: crate::engine::audio::PerceptionOwner::Gameplay {
                            event: sound.generation,
                        },
                        ..PlayRequest::default()
                    },
                );
            }
        }
        // Authoritative silence also retires a voice whose cosmetic stop was lost.
        for key in self.audio.guest_fence.sources() {
            if entities.guest_voice_cue(key).is_none()
                && audio.source_playing(SourceId(key), "tg_pursuit_shriek_loop")
            {
                audio.stop_source_with_fade(SourceId(key), 0.12);
            }
        }
    }

    pub(super) fn update_game_audio(&mut self) {
        self.install_pending_audio();
        for position in self.game.entities_mut().take_switch_clicks() {
            self.play_game_sound(
                "switch_click",
                Some(position),
                0.8,
                TimeDomain::Real,
                AudioBus::Effects,
            );
        }
        let active = self.gameplay_active() && !self.prop_hunt_concealed();
        self.audio
            .world
            .update_elevator_ride(self.game, active, &mut self.audio.system);
        if active {
            self.play_player_footstep();
            self.audio.world.update_doors(
                self.game.entities(),
                self.game.delta_seconds(),
                &mut self.audio.system,
                |cue, id, played| {
                    if self.bench.enabled() {
                        self.trace.record(
                            "audio_door",
                            self.load_generation,
                            &serde_json::json!({"cue":cue,"id":id,"played":played}).to_string(),
                        );
                    }
                },
            );
            for (position, cue) in self.game.entities_mut().take_elevator_sounds() {
                let _played = self.audio.system.play(
                    cue,
                    PlayRequest {
                        position: Some(position),
                        spatial: Some(true),
                        attenuation: Some([1.5, 12.0]),
                        gain: 0.7,
                        ..PlayRequest::default()
                    },
                );
            }
        } else {
            self.audio.world.reset_movement();
        }
        self.update_environment_audio();
        if active {
            self.audio
                .world
                .update_christmas(self.game, &self.items.world, &mut self.audio.system);
        }
        // Only live controls are visited, capped by the backend voice budget.
        // Routed entities publish their current transform through this seam.
        let listener = self.listener_pose().0;
        self.audio.system.update_source_positions(|source| {
            self.audio
                .world
                .source_position(source, listener)
                .or_else(|| source_position(source.0, self.game.entities(), &self.items))
        });
        self.update_guest_audio();
        let audio = &mut self.audio.system;
        let world_audio = &mut self.audio.world;
        self.items.world.drain_impact_audio(|impact, route| {
            let _played = world_audio.play_prop_impact(audio, self.game, impact, route);
        });
        self.audio.system.update_acoustic_doors(self.game.doors());
        self.audio
            .system
            .update_acoustic_elevators(self.game.world().elevators());
        self.audio.system.drain_events(|event| {
            if active {
                self.game.entities_mut().observe_audio_start(event);
            }
        });
        self.audio.capture_output();
    }

    fn install_pending_audio(&mut self) {
        let Some(playback) = self.audio.pending.take() else {
            return;
        };
        let _work = crate::engine::perf::workload::span("audio_install", 1);
        self.trace.mark("audio_begin", self.load_generation);
        let Playback {
            mut world,
            mut scene,
            recordings,
        } = *playback;
        // The listener is current by this point. A resume or safe arrival
        // may have restored live geometry and fixtures since preparation.
        world.light_toggles(&self.game.light_states());
        scene.reset_dynamic(self.game.doors(), self.game.world().elevators());
        self.audio.world = world;
        if let Err(error) = self.audio.system.install_prepared(scene, recordings) {
            crate::engine::logging::warn(format!("Level audio unavailable: {error}"));
        }
        self.trace.mark("audio_end", self.load_generation);
    }

    fn update_environment_audio(&mut self) {
        if self.audio.world.ready() && self.simulation_active() {
            let (listener_position, _) = self.listener_pose();
            self.audio.world.update_environment(
                self.game,
                listener_position,
                self.visual_delta_seconds(),
                &mut self.audio.system,
            );
        }
    }

    fn play_game_sound(
        &mut self,
        cue: &str,
        position: Option<Vec3>,
        gain: f32,
        time_domain: TimeDomain,
        bus: AudioBus,
    ) {
        // HVAC is owned by the one nearby-duct environment voice. Legacy
        // generic requests must not reintroduce global or stacked hum.
        let played = cue != HVAC_CUE
            && self.audio.system.play(
                cue,
                PlayRequest {
                    position,
                    gain,
                    time_domain,
                    bus,
                    ..PlayRequest::default()
                },
            );
        if self.bench.enabled() {
            self.trace.record("audio_cue", self.load_generation, &serde_json::json!({"cue":cue,"position":position.map(|point| point.to_array()),"gain":gain,"played":played}).to_string());
        }
    }

    pub(super) fn play_authored_sound(
        &mut self,
        entity: u64,
        sound: &str,
        gain: f32,
        looping: bool,
        time_domain: TimeDomain,
    ) {
        let position = source_position(entity, self.game.entities(), &self.items);
        // An expired/disabled owner cannot turn a queued positional voice into
        // listener-centred audio after disable, despawn or a world transition.
        if position.is_none() {
            return;
        }
        let mix = self.game.entities().audio_source_mix(entity, looping);
        // Existing room/vending emitters retain their authored identity and
        // actions, but HVAC playback is derived only from placed duct stock.
        let played = sound != HVAC_CUE
            && self.audio.world.play_authored(
                &mut self.audio.system,
                sound,
                PlayRequest {
                    source: Some(SourceId(entity)),
                    attenuation: mix.attenuation,
                    position,
                    direction: None,
                    spatial: mix.spatial,
                    gain,
                    looping: Some(looping),
                    time_domain,
                    bus: mix.bus,
                    perception: crate::engine::audio::PerceptionOwner::Playback,
                    cursor_seconds: 0.0,
                    replacement_fade: 0.0,
                },
            );
        if self.bench.enabled() {
            self.trace.record("audio_authored", self.load_generation, &serde_json::json!({"source":entity,"cue":sound,"position":position.map(|point| point.to_array()),"looping":looping,"played":played}).to_string());
        }
    }

    pub(super) fn play_item_sound(&mut self, key: u64) {
        let model = self
            .items
            .authored
            .iter()
            .find_map(|(body, _, model)| (*body == key).then_some(model.as_str()))
            .or_else(|| self.console_runtime.given_model(key));
        let Some(cue) = model.and_then(prop_cue) else {
            crate::game::session::audio::Handling::Grip
                .play(&mut self.audio.system, self.items.world.body_center(key));
            return;
        };
        self.play_game_sound(
            cue,
            self.items.world.body_center(key),
            0.7,
            TimeDomain::Real,
            AudioBus::Prop,
        );
    }
}

fn source_position(
    key: u64,
    world: &crate::engine::entities::EntityWorld,
    items: &super::item_runtime::Items,
) -> Option<Vec3> {
    let (instance, position) = world.audio_source_anchor(key)?;
    items
        .authored
        .iter()
        .find_map(|(body, id, _)| (id == instance).then_some(*body))
        .and_then(|body| items.world.body_center(body))
        .or(Some(position))
}
