//! Automatic world audio shared by the player and disposable editor sessions.
use super::Game;
use crate::engine::audio::{
    AudioBus, AudioSystem, PerceptionOwner, PlayRequest, SourceId, TimeDomain,
};
use crate::engine::door::DoorPhase;
use crate::engine::level::{
    LevelDef, LevelSurfaces, RoomAmbience, WaterSample, WaterSoundProfile, WaterVolume,
};
use crate::engine::loader::PropCatalog;
use crate::engine::physics::{ImpactAudio, ImpactEvent, ImpactRelease, ItemWorld, SurfaceMaterial};
use glam::{Mat4, Vec3};

pub mod christmas;
mod handling;
pub use handling::Handling;

fn play_impact_cue(audio: &mut AudioSystem, cue: &str, impact: ImpactEvent) -> bool {
    let dropped = impact.release == ImpactRelease::Dropped;
    // Ordinary drops preserve their one-metre footstep radius. Let a bottle's
    // quiet glass clink reach the standing player's ears from the floor.
    let drop_range = if cue == "impact_glass" {
        [0.35, 3.5]
    } else {
        [0.01, 1.0]
    };
    audio.play(
        cue,
        PlayRequest {
            perception: PerceptionOwner::Gameplay {
                event: impact.incident,
            },
            position: Some(impact.position),
            spatial: Some(true),
            attenuation: dropped.then_some(drop_range),
            bus: AudioBus::Prop,
            gain: if dropped {
                0.35 * impact.strength
            } else {
                impact.strength
            },
            ..PlayRequest::default()
        },
    )
}

const fn impact_cue(surface: SurfaceMaterial) -> &'static str {
    match surface {
        SurfaceMaterial::Wood => "impact_wood",
        SurfaceMaterial::Metal => "impact_metal",
        SurfaceMaterial::Glass => "impact_glass",
        SurfaceMaterial::Carpet
        | SurfaceMaterial::Grass
        | SurfaceMaterial::Sand
        | SurfaceMaterial::Snow => "impact_soft",
        SurfaceMaterial::Hard | SurfaceMaterial::Gravel | SurfaceMaterial::Water => "impact_hard",
    }
}

#[must_use]
pub fn prop_cue(model: &str) -> Option<&'static str> {
    if crate::engine::physics::prop_fracture::bottle_kind(model).is_some() {
        None
    } else if model.contains("rubber_duck") {
        Some("prop_duck")
    } else if model.contains("bell") {
        Some("prop_bell")
    } else if model.starts_with("arcade:bowling_ball_") {
        Some("prop_bowling")
    } else if model.contains("party_cup") {
        Some("prop_plastic")
    } else if model.contains("cup") || model.contains("plate") || model.contains("mug") {
        Some("prop_ceramic")
    } else if model.contains("bottle") || model.contains("ball") {
        Some("prop_plastic")
    } else {
        None
    }
}

pub fn play_bottle_shatter(audio: &mut AudioSystem, position: Vec3) -> bool {
    audio.play(
        "prop_glass_shatter",
        PlayRequest {
            position: Some(position),
            spatial: Some(true),
            looping: Some(false),
            bus: AudioBus::Prop,
            ..PlayRequest::default()
        },
    )
}

pub const HVAC_CUE: &str = "ambience_hvac";
const ELEVATOR_RIDE_SOURCE: SourceId = SourceId(u64::MAX - 4);

#[derive(Default)]
pub struct WorldAudio {
    doors: Vec<DoorState>,
    mechanisms: handling::Mechanisms,
    elevator_ride: Option<(String, Vec3)>,
    last_feet: Option<Vec3>,
    swimming: Option<WaterSample>,
    last_water_sound: Option<std::time::Instant>,
    distance: f32,
    environment_ready: bool,
    christmas: christmas::Props,
    fluorescents: Vec<(usize, Vec3, bool)>,
    nearest_pool: Option<usize>,
    ducts: Vec<DuctSource>,
    environment: [EnvironmentLoop; 4],
    pistol: super::pistol::PistolAudio,
}

struct DoorState {
    angle: f32,
    phase: DoorPhase,
    moving: bool,
    cooldown: f32,
}

/// One semantic footstep, shared by player playback and editor Play/Test.
#[derive(Debug, Clone, Copy)]
pub struct PlayerFootstep {
    pub cue: &'static str,
    pub origin: Vec3,
    contact: Vec3,
    profile: Option<WaterSoundProfile>,
    pub movement: crate::engine::ai::perception::PlayerMovement,
    pub serial: u64,
}

impl PlayerFootstep {
    /// Preserve surface mix/cadence, with walking louder than crouch walking.
    #[must_use]
    pub fn request(self) -> PlayRequest {
        PlayRequest {
            position: Some(self.contact),
            spatial: Some(true),
            attenuation: Some([2.0, 24.0]),
            gain: match self.movement {
                crate::engine::ai::perception::PlayerMovement::Walking => 0.65,
                crate::engine::ai::perception::PlayerMovement::Crouched => 0.35,
            } * match self.profile {
                Some(WaterSoundProfile::QuietPool) => 0.70,
                None => 1.0,
            },
            time_domain: TimeDomain::Real,
            perception: crate::engine::audio::PerceptionOwner::Gameplay { event: self.serial },
            ..PlayRequest::default()
        }
    }
}

impl WorldAudio {
    pub(crate) fn play_prop_impact(
        &mut self,
        audio: &mut AudioSystem,
        game: &mut Game,
        impact: ImpactEvent,
        route: ImpactAudio,
    ) -> bool {
        if route == ImpactAudio::PistolCasing {
            return self.play_pistol(audio, super::pistol::Cue::Casing, Some(impact.position));
        }
        game.entities_mut().note_guest_impact(impact);
        if route == ImpactAudio::ReplacedByShatter {
            return false;
        }
        let dropped = impact.release == ImpactRelease::Dropped;
        let radius = if dropped {
            1.0
        } else {
            impact.strength.clamp(0.0, 1.0) * 8.0
        };
        game.entities_mut()
            .note_stimulus(impact.position, radius, "impact", None);
        let position = impact.position;
        let cue = if route == ImpactAudio::BottleGlass {
            "impact_glass"
        } else if impact.surface == SurfaceMaterial::Water
            && game
                .water
                .sample(position.x, position.z, position.y - 0.03)
                .is_some_and(|water| {
                    water.sound_profile == Some(WaterSoundProfile::QuietPool)
                        && (water.surface_y - position.y).abs() <= 0.03
                })
        {
            // Only an admitted physical contact at the waterline can replace
            // this impact. Rendered ripples never publish a sound.
            "quiet_transition"
        } else if dropped {
            footstep_cue(impact.surface)
        } else {
            impact_cue(impact.surface)
        };
        play_impact_cue(audio, cue, impact)
    }

    pub fn play_pistol(
        &mut self,
        system: &mut AudioSystem,
        cue: super::pistol::Cue,
        position: Option<Vec3>,
    ) -> bool {
        self.pistol.play(system, cue, position)
    }

    /// A short in-car motor cue follows the sealed ride, never idle door closure.
    pub fn update_elevator_ride(&mut self, game: &Game, active: bool, system: &mut AudioSystem) {
        let feet = Vec3::new(
            game.player_position.x,
            game.feet_y(),
            game.player_position.z,
        );
        let next = active
            .then(|| {
                game.entities().elevators().iter().find(|e| {
                    matches!(
                        e.phase,
                        crate::engine::elevator::Phase::Moving
                            | crate::engine::elevator::Phase::Loading
                    ) && e.contains(feet, 0.25)
                })
            })
            .flatten()
            .map(|e| e.def.id.as_str());
        if self.elevator_ride.as_ref().map(|(id, _)| id.as_str()) == next {
            if let Some((_, position)) = &mut self.elevator_ride {
                *position = game.player_position;
            }
            return;
        }
        system.stop_source(ELEVATOR_RIDE_SOURCE);
        self.elevator_ride = None;
        if let Some(id) = next
            && system.play(
                "elevator_travel",
                PlayRequest {
                    source: Some(ELEVATOR_RIDE_SOURCE),
                    spatial: Some(false),
                    looping: Some(false),
                    gain: 0.8,
                    time_domain: TimeDomain::Real,
                    ..PlayRequest::default()
                },
            )
        {
            self.elevator_ride = Some((id.into(), game.player_position));
        }
    }

    pub(crate) fn play_authored(
        &mut self,
        system: &mut AudioSystem,
        cue: &str,
        request: PlayRequest,
    ) -> bool {
        self.christmas.play(system, cue, request)
    }

    pub(crate) fn stop_authored(&mut self, system: &mut AudioSystem, source: SourceId) {
        self.christmas.stop(system, source);
    }

    pub(crate) fn update_christmas(
        &mut self,
        game: &Game,
        items: &ItemWorld,
        system: &mut AudioSystem,
    ) {
        self.christmas
            .update(game.entities(), items, game.world_delta_seconds(), system);
    }

    pub(crate) const fn christmas_witness(&self) -> christmas::Witness {
        self.christmas.witness
    }

    pub const fn ready(&self) -> bool {
        self.environment_ready
    }

    pub const fn reset_movement(&mut self) {
        self.last_feet = None;
        self.swimming = None;
        self.distance = 0.0;
    }

    pub(crate) fn restart_playback(&mut self, system: &mut AudioSystem, game: &Game) {
        system.restart_world_playback(game.doors(), game.world().elevators());
        self.light_toggles(&game.light_states());
        self.doors.clear();
        self.mechanisms = handling::Mechanisms::default();
        self.elevator_ride = None;
        self.reset_movement();
        self.nearest_pool = None;
        self.last_water_sound = None;
        self.christmas.restart_playback();
        self.environment = Default::default();
        self.pistol = super::pistol::PistolAudio::default();
    }

    pub fn light_toggles(&mut self, toggles: &[(usize, bool)]) {
        for (index, _, enabled) in &mut self.fluorescents {
            if let Some((_, on)) = toggles.iter().find(|(changed, _)| changed == index) {
                *enabled = *on;
            }
        }
    }

    pub fn prepare(&mut self, level: &LevelDef, catalog: &PropCatalog, states: &[(usize, bool)]) {
        let _work = crate::engine::perf::workload::span("world_audio", 1);
        let surfaces = crate::engine::level::LevelSurfaces::new(level);
        self.fluorescents = level
            .ceiling_lights
            .iter()
            .enumerate()
            .filter(|(_, fixture)| {
                matches!(
                    crate::engine::lighting::fixture_profile(&fixture.fixture).kind,
                    crate::engine::lighting::FixtureKind::FluorescentPanel
                        | crate::engine::lighting::FixtureKind::BlacklightTube
                )
            })
            .map(|(index, fixture)| {
                (
                    index,
                    Vec3::new(
                        fixture.x,
                        fixture
                            .y
                            .unwrap_or_else(|| surfaces.ceiling_y_at(fixture.x, fixture.z)),
                        fixture.z,
                    ),
                    states
                        .iter()
                        .find(|(key, _)| *key == index)
                        .map_or(fixture.enabled, |(_, on)| *on),
                )
            })
            .collect();
        self.nearest_pool = None;
        self.ducts = duct_sources(level, catalog);
        self.christmas.prepare(level);
        self.environment_ready = true;
    }

    pub fn update_environment(
        &mut self,
        game: &Game,
        listener: Vec3,
        delta: f32,
        system: &mut AudioSystem,
    ) {
        // Air follows the listening space. A cinematic camera cannot change the
        // player's programme or restart it at a cut.
        let (air, music) = system.room_audio_at(listener);
        system.set_music(if listener == game.player_position {
            music
        } else {
            system.room_audio_at(game.player_position).1
        });
        let fluorescent = nearest(
            listener,
            self.fluorescents
                .iter()
                .filter_map(|(_, position, on)| on.then_some(*position)),
        );
        let water = nearest_water(game.water.volumes(), listener, self.nearest_pool);
        self.nearest_pool = water.map(|point| point.index);
        let pool = water.map(|point| point.position);
        let profile = water.and_then(|point| point.profile);
        let room = match air {
            Some(RoomAmbience::QuietAir) => Some(listener),
            None => nearest(listener, fluorescent.into_iter().chain(pool)),
        };
        let duct = nearest(
            listener,
            self.ducts.iter().map(|duct| duct.nearest(listener)),
        );
        let targets = [
            (Environment::Fluorescent, fluorescent),
            (Environment::Water(profile), pool),
            (Environment::Room(air), room),
            (Environment::Duct, duct),
        ];
        for (voice, (selection, position)) in self.environment.iter_mut().zip(targets) {
            voice.update(system, listener, selection, position, delta);
        }
    }

    fn update_swimming(&mut self, game: &mut Game, feet: Vec3, system: &mut AudioSystem) {
        let middle = game.body_height().mul_add(0.5, feet.y);
        let current = game
            .water
            .sample(feet.x, feet.z, middle)
            .filter(|sample| game.deep_water_under(Some(*sample)));
        let previous = std::mem::replace(&mut self.swimming, current);
        let Some(prior_feet) = self.last_feet else {
            return;
        };
        if prior_feet.distance_squared(feet) > 1.0
            || previous.is_some() == current.is_some()
            || self
                .last_water_sound
                .is_some_and(|last| last.elapsed() < std::time::Duration::from_millis(750))
        {
            return;
        }
        // The exit can already be on dry deck. Keep the actual waterline and
        // sound profile of the bath just left.
        let Some(water) = current.or(previous) else {
            return;
        };
        let entering = current.is_some();
        let wet = if entering { feet } else { prior_feet };
        // Keep the original 24 m × 0.38 × 0.70/0.45 hearing distances
        // independent of the recording, device, listener and volume sliders.
        let radius = if entering { 6.384 } else { 4.104 };
        game.entities_mut()
            .note_stimulus(Vec3::new(feet.x, middle, feet.z), radius, "sound", None);
        let (cue, gain) = match water.sound_profile {
            Some(WaterSoundProfile::QuietPool) => {
                ("quiet_transition", if entering { 0.40 } else { 0.25 })
            }
            None => ("water_transition", if entering { 0.70 } else { 0.45 }),
        };
        self.last_water_sound = Some(std::time::Instant::now());
        let _played = system.play(
            cue,
            PlayRequest {
                position: Some(Vec3::new(wet.x, water.surface_y + 0.03, wet.z)),
                spatial: Some(true),
                attenuation: Some([2.0, 24.0]),
                gain,
                time_domain: TimeDomain::Real,
                perception: PerceptionOwner::Gameplay {
                    event: game.frame_count(),
                },
                ..PlayRequest::default()
            },
        );
    }

    pub fn footstep(
        &mut self,
        game: &mut Game,
        items: &ItemWorld,
        system: &mut AudioSystem,
    ) -> Option<PlayerFootstep> {
        let feet = Vec3::new(
            game.player_position.x,
            game.feet_y(),
            game.player_position.z,
        );
        if game.noclip_enabled() {
            self.reset_movement();
            return None;
        }
        self.update_swimming(game, feet, system);
        let last_position = self.last_feet.replace(feet);
        if game.is_climbing() || game.is_swimming() || self.swimming.is_some() || !game.grounded {
            self.distance = 0.0;
            return None;
        }
        let previous = last_position?;
        let travel = (feet.x - previous.x).hypot(feet.z - previous.z);
        // Teleports/recovery cannot create a burst of footsteps.
        if !travel.is_finite() || travel > 1.0 || (feet.y - previous.y).abs() > 0.6 {
            self.distance = 0.0;
            return None;
        }
        // A shorter crouch stride cannot release buffered travel while at rest.
        if travel <= 0.0 {
            return None;
        }
        self.distance += travel;
        let stride = if game.is_crouched() { 0.8 } else { 1.35 };
        if self.distance < stride {
            return None;
        }
        self.distance %= stride;
        let water = game
            .water
            .sample(feet.x, feet.z, feet.y + 0.05)
            .filter(|sample| feet.y + 0.05 >= sample.bottom_y);
        let profile = water.and_then(|sample| sample.sound_profile);
        let cue = match profile {
            Some(WaterSoundProfile::QuietPool) => "quiet_wade",
            None if water.is_some() => "footstep_water",
            None => footstep_cue(
                items
                    .floor_material_at(feet)
                    .map_or(SurfaceMaterial::Hard, SurfaceMaterial::from_material_id),
            ),
        };
        let movement = if game.is_crouched() {
            crate::engine::ai::perception::PlayerMovement::Crouched
        } else {
            crate::engine::ai::perception::PlayerMovement::Walking
        };
        let origin = Vec3::new(feet.x, game.body_height().mul_add(0.5, feet.y), feet.z);
        let serial = game.entities_mut().note_player_footstep(origin, movement);
        // A just-played swim exit covers this wet contact, but hearing and
        // stride still advance even if its audible duplicate is suppressed.
        if water.is_some()
            && self
                .last_water_sound
                .is_some_and(|last| last.elapsed() < std::time::Duration::from_millis(250))
        {
            return None;
        }
        Some(PlayerFootstep {
            cue,
            origin,
            contact: Vec3::new(
                feet.x,
                water.map_or(feet.y, |sample| sample.surface_y) + 0.08,
                feet.z,
            ),
            profile,
            movement,
            serial,
        })
    }

    pub fn update_doors(
        &mut self,
        world: &crate::engine::entities::EntityWorld,
        delta: f32,
        system: &mut AudioSystem,
        mut observe: impl FnMut(&str, &str, bool),
    ) {
        self.mechanisms.update(world, system);
        let doors = world.doors();
        if self.doors.len() != doors.len() {
            self.doors = doors
                .iter()
                .map(|door| DoorState {
                    angle: door.angle(),
                    phase: door.phase(),
                    moving: false,
                    cooldown: 0.0,
                })
                .collect();
            return;
        }
        for (door, previous) in doors.iter().zip(&mut self.doors) {
            previous.cooldown = (previous.cooldown - delta).max(0.0);
            let moved = (door.angle() - previous.angle).abs() > 1.0e-5;
            if moved
                && (!previous.moving || opening(previous.phase) != opening(door.phase()))
                && previous.cooldown <= 0.0
            {
                let cue = match door.phase() {
                    DoorPhase::Opening | DoorPhase::Open => "door_open",
                    DoorPhase::Closing | DoorPhase::Closed => "door_close",
                };
                let played = system.play(
                    cue,
                    PlayRequest {
                        position: Some(Vec3::new(door.def.x, door.base_y() + 1.0, door.def.z)),
                        ..PlayRequest::default()
                    },
                );
                observe(cue, &door.def.id, played);
                previous.cooldown = 0.15;
            }
            previous.angle = door.angle();
            previous.phase = door.phase();
            previous.moving = moved;
        }
    }

    pub fn source_position(&self, source: SourceId, listener: Vec3) -> Option<Vec3> {
        if let Some(origin) = self.pistol.position(source, listener) {
            return Some(origin);
        }
        if source == ELEVATOR_RIDE_SOURCE {
            return self.elevator_ride.as_ref().map(|(_, position)| *position);
        }
        self.environment
            .iter()
            .find(|voice| voice.playing.is_some_and(|bed| bed.source() == source))
            .and_then(|voice| voice.position)
    }
}

#[derive(Default)]
struct EnvironmentLoop {
    playing: Option<Environment>,
    position: Option<Vec3>,
    /// Normalized envelope. Recording trims are applied exactly once on output.
    gain: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Environment {
    Fluorescent,
    Water(Option<WaterSoundProfile>),
    Room(Option<RoomAmbience>),
    Duct,
}

impl Environment {
    // These stable owners are disjoint from the authored-entity identity space.
    const fn source(self) -> SourceId {
        SourceId(match self {
            Self::Fluorescent => u64::MAX,
            Self::Water(_) => u64::MAX - 1,
            Self::Room(_) => u64::MAX - 2,
            Self::Duct => u64::MAX - 3,
        })
    }

    const fn recording(self) -> (&'static str, Option<[f32; 2]>) {
        match self {
            Self::Fluorescent => ("fluorescent_buzz", Some([0.5, 6.5])),
            Self::Water(None) => ("pool_lapping", Some([1.5, 11.0])),
            Self::Water(Some(WaterSoundProfile::QuietPool)) => ("quiet_pool", Some([1.25, 7.0])),
            Self::Room(None) => ("empty_room", Some([4.0, 18.0])),
            Self::Room(Some(RoomAmbience::QuietAir)) => ("quiet_air", None),
            Self::Duct => (HVAC_CUE, Some([0.75, 8.0])),
        }
    }

    const fn gain(self, envelope: f32) -> f32 {
        if matches!(self, Self::Water(Some(WaterSoundProfile::QuietPool))) {
            envelope * 0.20
        } else {
            envelope
        }
    }
}

impl EnvironmentLoop {
    fn update(
        &mut self,
        system: &mut AudioSystem,
        listener: Vec3,
        selection: Environment,
        position: Option<Vec3>,
        delta: f32,
    ) {
        let (cue, attenuation) = selection.recording();
        let target = position.filter(|point| {
            attenuation.is_none_or(|[_, far]| point.distance_squared(listener) < far * far)
        });
        let changing = self.playing.is_some_and(|current| current != selection);
        let audible = target.is_some() && !changing;
        // Briefly fade through silence when changing recordings. Keep advancing
        // the existing cursor on ties, adjoining shelves and reversals.
        let seconds = if changing { 0.045 } else { 0.35 };
        let blend = 1.0 - (-delta.clamp(0.0, 0.1) / seconds).exp();
        self.gain = (f32::from(u8::from(audible)) - self.gain).mul_add(blend, self.gain);
        if let Some(point) = target.filter(|_| !changing) {
            // Water and ducts must stay on a real surface, including when the
            // closest point jumps across dry deck between disjoint basins.
            self.position = Some(match selection {
                Environment::Duct | Environment::Water(_) | Environment::Room(Some(_)) => point,
                Environment::Fluorescent | Environment::Room(None) => {
                    self.position.map_or(point, |old| old.lerp(point, blend))
                }
            });
        }
        if let Some(current) = self.playing {
            if !audible && self.gain < 0.001 {
                system.stop_source(current.source());
                *self = Self::default();
            } else {
                system.set_source_gain(current.source(), current.gain(self.gain));
            }
        } else if audible
            && system.play(
                cue,
                PlayRequest {
                    source: Some(selection.source()),
                    position: self.position,
                    spatial: Some(attenuation.is_some()),
                    looping: Some(true),
                    gain: selection.gain(self.gain),
                    attenuation,
                    time_domain: TimeDomain::Real,
                    bus: AudioBus::Ambient,
                    ..PlayRequest::default()
                },
            )
        {
            self.playing = Some(selection);
        }
    }
}

/// Immutable acoustic envelope using the same transform as the rendered stock.
/// The fitted box handles either horizontal direction and vertical up/down.
struct DuctSource {
    transform: Mat4,
    inverse: Mat4,
    minimum: Vec3,
    maximum: Vec3,
}

impl DuctSource {
    fn nearest(&self, listener: Vec3) -> Vec3 {
        let local = self.inverse.transform_point3(listener);
        self.transform
            .transform_point3(local.clamp(self.minimum, self.maximum))
    }
}

fn duct_sources(level: &LevelDef, catalog: &PropCatalog) -> Vec<DuctSource> {
    let surfaces = LevelSurfaces::new(level);
    level
        .props
        .iter()
        .filter_map(|prop| {
            let entry = catalog.assets().placeable(&prop.model)?;
            if prop.is_physics_movable() || !entry.tags.iter().any(|tag| tag == "hvac-duct") {
                return None;
            }
            let [width, height, depth] = entry.size?;
            let transform =
                prop.placement_matrix(surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0));
            let inverse = transform.inverse();
            (transform.is_finite() && inverse.is_finite()).then_some(DuctSource {
                transform,
                inverse,
                minimum: Vec3::new(-width * 0.5, 0.0, -depth * 0.5),
                maximum: Vec3::new(width * 0.5, height, depth * 0.5),
            })
        })
        .collect()
}

fn nearest(listener: Vec3, points: impl Iterator<Item = Vec3>) -> Option<Vec3> {
    points.min_by(|a, b| {
        a.distance_squared(listener)
            .total_cmp(&b.distance_squared(listener))
    })
}

#[derive(Clone, Copy)]
struct WaterPoint {
    index: usize,
    position: Vec3,
    profile: Option<WaterSoundProfile>,
}

fn nearest_water(
    volumes: &[WaterVolume],
    listener: Vec3,
    previous: Option<usize>,
) -> Option<WaterPoint> {
    let point = |(index, volume): (usize, &WaterVolume)| WaterPoint {
        index,
        position: water_point(volume, listener),
        profile: volume.sound_profile,
    };
    let closest = volumes
        .iter()
        .enumerate()
        .filter(|(_, volume)| volume.enabled)
        .map(point)
        .min_by(|a, b| {
            a.position
                .distance_squared(listener)
                .total_cmp(&b.position.distance_squared(listener))
        })?;
    if let Some(index) = previous
        && index != closest.index
        && let Some(volume) = volumes.get(index).filter(|v| v.enabled)
    {
        let last = point((index, volume));
        // A centimetre of hysteresis stops roundoff at seams swapping owners.
        if last.position.distance(listener) <= closest.position.distance(listener) + 0.01 {
            return Some(last);
        }
    }
    Some(closest)
}

fn water_point(water: &WaterVolume, listener: Vec3) -> Vec3 {
    if water.radius > 0.0 {
        let (x, z) = water.center();
        let offset = Vec3::new(listener.x - x, 0.0, listener.z - z);
        let bounded = offset.clamp_length_max(water.radius);
        return Vec3::new(x + bounded.x, water.surface_y, z + bounded.z);
    }
    Vec3::new(
        listener.x.clamp(water.x0, water.x1),
        water.surface_y,
        listener.z.clamp(water.z0, water.z1),
    )
}

const fn footstep_cue(surface: SurfaceMaterial) -> &'static str {
    match surface {
        SurfaceMaterial::Carpet => "footstep_carpet",
        SurfaceMaterial::Wood => "footstep_wood",
        SurfaceMaterial::Grass => "footstep_grass",
        SurfaceMaterial::Gravel => "footstep_gravel",
        SurfaceMaterial::Sand => "footstep_sand",
        SurfaceMaterial::Snow => "footstep_snow",
        SurfaceMaterial::Water => "footstep_water",
        SurfaceMaterial::Hard | SurfaceMaterial::Metal | SurfaceMaterial::Glass => "footstep_hard",
    }
}

const fn opening(phase: DoorPhase) -> bool {
    matches!(phase, DoorPhase::Opening | DoorPhase::Open)
}

/// Optional genuine post-mixer PCM evidence. Enabled only in explicit native
/// acceptance; ordinary play has no file, capture allocation or output work.
pub struct Capture {
    file: std::fs::File,
    buffer: Box<[[f32; 2]]>,
    frames: u32,
    bytes: Vec<u8>,
}

impl Capture {
    pub const fn frames(&self) -> u32 {
        self.frames
    }

    pub fn new() -> Option<Self> {
        use std::io::Write;
        if std::env::var("PLACES_AUDIO_CAPTURE").as_deref() != Ok("1")
            || std::env::var("PLACES_BENCH").as_deref() != Ok("1")
        {
            return None;
        }
        let path = crate::engine::paths::user()
            .ok()?
            .data
            .join("native-audio.wav");
        let mut file = std::fs::File::create(path).ok()?;
        file.write_all(&[0_u8; 44]).ok()?;
        Some(Self {
            file,
            buffer: vec![[0.0; 2]; 4096].into_boxed_slice(),
            frames: 0,
            bytes: Vec::with_capacity(32_768),
        })
    }

    pub fn drain(&mut self, system: &mut AudioSystem) {
        use std::io::Write;
        let count = system.drain_capture(&mut self.buffer);
        self.bytes.clear();
        for frame in self.buffer.iter().take(count) {
            if self.frames >= 2_880_000 {
                break;
            }
            for sample in frame {
                self.bytes.extend_from_slice(&sample.to_le_bytes());
            }
            self.frames = self.frames.saturating_add(1);
        }
        let _written = self.file.write_all(&self.bytes);
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        use std::io::{Seek, SeekFrom, Write};
        let data_bytes = self.frames.saturating_mul(8);
        let mut header = Vec::with_capacity(44);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16_u32.to_le_bytes());
        header.extend_from_slice(&3_u16.to_le_bytes());
        header.extend_from_slice(&2_u16.to_le_bytes());
        header.extend_from_slice(&48_000_u32.to_le_bytes());
        header.extend_from_slice(&384_000_u32.to_le_bytes());
        header.extend_from_slice(&8_u16.to_le_bytes());
        header.extend_from_slice(&32_u16.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&data_bytes.to_le_bytes());
        if self.file.seek(SeekFrom::Start(0)).is_ok() {
            let _written = self.file.write_all(&header);
        }
    }
}
