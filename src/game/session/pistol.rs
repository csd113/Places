//! Single-player input and presentation adapters for the starter pistol.
use super::{Game, player_colour::PlayerColour};
use crate::engine::{
    audio::{AudioBus, AudioSystem, PlayRequest, SourceId, TimeDomain},
    health::DamageTiming,
    physics::ItemWorld,
    render::{DrawableSize, RenderCamera, Renderer},
    rules::pistol::{self, MagazineState, ReloadCues, Trigger},
    tools::{ToolViewKind, ToolViewPose},
};
use glam::{Mat3, Quat, Vec3};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolInput {
    Click { held: Option<u64> },
    ToggleCrowbar,
    TogglePistol,
    Reload,
}

pub const fn tool_key(game: &Game, key: sdl3::keyboard::Keycode) -> Option<ToolInput> {
    use sdl3::keyboard::Keycode;
    let settings = game.entities().tool_settings();
    if !settings.pistol {
        return None;
    }
    if matches!(key, Keycode::_1) && settings.crowbar {
        Some(ToolInput::ToggleCrowbar)
    } else if matches!(key, Keycode::_2) {
        Some(ToolInput::TogglePistol)
    } else if matches!(key, Keycode::R) {
        Some(ToolInput::Reload)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    Fire,
    Empty,
    MagazineOut,
    MagazineIn,
    Slide,
    Impact,
    Pickup,
    Casing,
}

impl Cue {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Fire => "pistol_fire",
            Self::Empty => "pistol_empty",
            Self::MagazineOut => "pistol_magazine_out",
            Self::MagazineIn => "pistol_magazine_in",
            Self::Slide => "pistol_slide",
            Self::Impact => "pistol_impact",
            Self::Pickup => "pistol_pickup",
            Self::Casing => "pistol_casing",
        }
    }

    const fn slots(self) -> (u64, u64) {
        match self {
            Self::Fire => (0, 3),
            Self::Empty => (3, 1),
            Self::MagazineOut => (4, 1),
            Self::MagazineIn => (5, 1),
            Self::Slide => (6, 1),
            Self::Impact => (7, 2),
            Self::Pickup => (9, 1),
            Self::Casing => (10, 2),
        }
    }
}

const PISTOL_SOURCE_BASE: u64 = u64::MAX - 400;
const PISTOL_SOURCE_COUNT: usize = 12;

#[derive(Clone, Copy)]
enum PistolSoundOrigin {
    Listener,
    World(Vec3),
}

/// Keeps each bounded one-shot slot resolvable for its lifetime. These
/// application-owned IDs do not refer to entities the mixer can follow.
#[derive(Default)]
pub(in crate::game) struct PistolAudio {
    positions: [Option<PistolSoundOrigin>; PISTOL_SOURCE_COUNT],
}

impl PistolAudio {
    fn slot(source: SourceId) -> Option<usize> {
        usize::try_from(PISTOL_SOURCE_BASE.checked_sub(source.0)?).ok()
    }

    fn remember_position(&mut self, source: SourceId, position: Option<Vec3>) {
        if let Some(slot) = Self::slot(source).and_then(|index| self.positions.get_mut(index)) {
            *slot = Some(position.map_or(PistolSoundOrigin::Listener, PistolSoundOrigin::World));
        }
    }

    pub(in crate::game) fn position(&self, source: SourceId, listener: Vec3) -> Option<Vec3> {
        match self.positions.get(Self::slot(source)?)?.as_ref()? {
            PistolSoundOrigin::Listener => Some(listener),
            PistolSoundOrigin::World(point) => Some(*point),
        }
    }

    pub(in crate::game) fn play(
        &mut self,
        audio: &mut AudioSystem,
        cue: Cue,
        position: Option<Vec3>,
    ) -> bool {
        let id = cue.id();
        let (offset, count) = cue.slots();
        let Some(source) = (offset..offset.saturating_add(count))
            .filter_map(|slot| PISTOL_SOURCE_BASE.checked_sub(slot).map(SourceId))
            .find(|source| !audio.source_playing(*source, id))
        else {
            return false;
        };
        let played = audio.play(
            id,
            PlayRequest {
                source: Some(source),
                position,
                spatial: Some(position.is_some()),
                time_domain: TimeDomain::World,
                bus: AudioBus::Effects,
                ..PlayRequest::default()
            },
        );
        if played {
            self.remember_position(source, position);
        }
        played
    }
}

impl Game {
    pub(in crate::game) fn reconcile_horde_peer_ammo(
        &mut self,
        ammo: crate::engine::rules::pistol::AmmoReadout,
    ) {
        self.reconcile_tools();
        self.tools.pistol.set_mode(pistol::AmmoMode::Off);
        self.tools.pistol.reconcile_horde_ammo(ammo);
    }

    pub(crate) fn begin_pistol_reload(&mut self) -> bool {
        self.pistol_equipped() && self.tools.pistol.begin_reload()
    }

    pub(crate) fn advance_pistol(&mut self) -> ReloadCues {
        self.reconcile_tools();
        if self.form_model().is_some() {
            self.tools.pistol.cancel_reload();
        }
        self.tools.pistol.advance(self.sim_delta_seconds())
    }

    pub(crate) fn collect_pistol_magazine(&mut self) -> bool {
        self.reconcile_tools();
        if !self.entities().tool_settings().pistol {
            return false;
        }
        if self.entities().has_horde() {
            return self.tools.pistol.supply_reserve(pistol::HORDE_RESERVE);
        }
        self.tools.pistol.add_magazine()
    }
}

pub struct Discharge {
    pub trigger: Trigger,
    pub impact: Option<crate::engine::render::ShotImpact>,
    pub casing_key: Option<u64>,
}

const PICKUP_KEY: u64 = u64::MAX - 11_000;
const HELD_PISTOL_KEY: u64 = u64::MAX - (1_u64 << 32);

struct Pickup {
    key: u64,
    position: Vec3,
    rotation: Quat,
    scale: f32,
    available: bool,
}

#[derive(Default)]
pub struct Scene {
    pickups: Vec<Pickup>,
    held_models: [Option<u64>; crate::engine::entities::npc_pistol::MAX_HOLDERS],
}

impl Scene {
    pub(crate) fn install(
        &mut self,
        level: &crate::engine::level::LevelDef,
        renderer: &mut Renderer,
    ) {
        let surfaces = crate::engine::level::LevelSurfaces::new(level);
        self.pickups = level
            .props
            .iter()
            .filter(|prop| pistol::is_pickup(level, prop))
            .take(pistol::MAX_PICKUPS)
            .zip(0..)
            .map(|(prop, index)| {
                let pose =
                    prop.placement_matrix(surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0));
                let key = PICKUP_KEY.saturating_sub(index);
                let (scale, rotation, position) = pose.to_scale_rotation_translation();
                let available = renderer.spawn_runtime_model(
                    key,
                    pistol::MAGAZINE_MODEL,
                    position.to_array(),
                    0.0,
                    scale.x,
                ) && renderer.set_runtime_model_pose(
                    key,
                    position.to_array(),
                    rotation.to_array(),
                );
                if !available {
                    crate::engine::logging::warn_once(
                        "pistol-pickup",
                        "Unable to draw a starter pistol magazine",
                    );
                }
                Pickup {
                    key,
                    position,
                    rotation,
                    scale: scale.x,
                    available,
                }
            })
            .collect();
        self.held_models.fill(None);
    }

    pub(crate) fn reset(&mut self, renderer: &mut Renderer, world: &mut ItemWorld) {
        renderer.clear_blood();
        renderer.clear_pistol_casings(world);
        for item in &mut self.pickups {
            if renderer.runtime_model_world_bounds(item.key).is_none() {
                let _spawned = renderer.spawn_runtime_model(
                    item.key,
                    pistol::MAGAZINE_MODEL,
                    item.position.to_array(),
                    0.0,
                    item.scale,
                );
            }
            item.available = renderer.set_runtime_model_pose(
                item.key,
                item.position.to_array(),
                item.rotation.to_array(),
            ) && renderer.set_runtime_model_visible(item.key, true);
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite authored positions and the current player contact capsule."
    )]
    pub(crate) fn collect(
        &mut self,
        game: &mut Game,
        renderer: &mut Renderer,
        mut cue: impl FnMut(Vec3),
    ) {
        let feet = Vec3::new(
            game.player_position.x,
            game.feet_y(),
            game.player_position.z,
        );
        for item in &mut self.pickups {
            let offset = item.position - feet;
            if item.available
                && offset.y.abs() <= 0.35
                && offset.x.hypot(offset.z) < 0.42
                && game.collect_pistol_magazine()
            {
                item.available = false;
                let _visible = renderer.set_runtime_model_visible(item.key, false);
                cue(item.position);
            }
        }
    }

    pub(crate) fn sync_npcs(
        &mut self,
        world: &crate::engine::entities::EntityWorld,
        renderer: &mut Renderer,
        replica: Option<(&str, f32)>,
    ) {
        let holders = world
            .npc_pistol_poses()
            .map(|(handle, id, age)| (handle.index(), id, age))
            .chain(replica.map(|(id, age)| (u32::MAX, id, age)));
        self.sync_holders(renderer, false, holders);
    }

    pub(in crate::game) fn sync_holders<'a>(
        &mut self,
        renderer: &mut Renderer,
        replica: bool,
        holders: impl Iterator<Item = (u32, &'a str, f32)>,
    ) {
        let mut live = [None; crate::engine::entities::npc_pistol::MAX_HOLDERS];
        for (slot, (index, id, since_shot)) in live.iter_mut().zip(holders) {
            let Some(hand) = renderer.character_socket_transform(id, "hand.R") else {
                continue;
            };
            let grip = hand
                .mul_mat4(&glam::Mat4::from_translation(Vec3::new(0.0, 0.061, 0.0)))
                .mul_mat4(&glam::Mat4::from_quat(Quat::from_rotation_z(
                    -std::f32::consts::FRAC_PI_2,
                )));
            let (scale, rotation, position) = grip.to_scale_rotation_translation();
            let key = HELD_PISTOL_KEY.saturating_sub(u64::from(index));
            if renderer.runtime_model_world_bounds(key).is_none() {
                let _spawned = renderer.spawn_runtime_model(
                    key,
                    pistol::NPC_MODEL,
                    position.to_array(),
                    0.0,
                    scale.x,
                );
            }
            let posed = if replica {
                renderer.pose_replica(key, crate::engine::scene::ReplicaPose::Tool(grip))
            } else {
                renderer.set_runtime_model_pose(key, position.to_array(), rotation.to_array())
            };
            if posed {
                let trigger = (1.0 - since_shot / pistol::CYCLE_SECONDS).clamp(0.0, 1.0);
                renderer.set_authored_grip(
                    id,
                    crate::engine::scene::AuthoredGrip::Pistol {
                        socket: grip,
                        trigger,
                    },
                );
                *slot = Some(key);
            }
        }
        for key in self.held_models.into_iter().flatten() {
            if !live.contains(&Some(key)) {
                let _removed = renderer.despawn_runtime_model(key);
            }
        }
        self.held_models = live;
    }
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "Live NPC firing positions and bounded cosmetic offsets."
)]
pub fn npc_shot(
    renderer: &mut Renderer,
    world: &mut ItemWorld,
    source: &str,
    origin: Vec3,
    aim: Vec3,
    mut emit: impl FnMut(Cue, Option<Vec3>),
) {
    let direction = aim - origin;
    let unit = direction.normalize_or(Vec3::NEG_Z);
    let side = unit.cross(Vec3::Y).normalize_or(Vec3::X);
    let _casing = renderer.spawn_pistol_casing(
        world,
        origin + unit * 0.24 + side * 0.23,
        side * 1.45 + Vec3::Y * 0.55,
    );
    emit(Cue::Fire, Some(origin));
    let segment = direction + unit * 0.60;
    if let Some(impact) = renderer.pistol_impact(origin, segment, source, || {
        unit * world.pistol_architecture_reach(origin, unit, segment.length())
    }) {
        emit(Cue::Impact, Some(impact.position));
    }
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "Finite player camera vectors and bounded cosmetic offsets."
)]
pub fn player_click(
    game: &mut Game,
    world: &mut ItemWorld,
    renderer: &mut Renderer,
    item_identity: impl FnOnce(u64) -> Option<String>,
) -> Discharge {
    let trigger = if game.pistol_equipped() && world.held().is_none() {
        if game.is_horde_guest() {
            game.tools.pistol.pull_horde_peer_trigger()
        } else {
            game.tools.pistol.pull_trigger()
        }
    } else {
        Trigger::Ignored
    };
    match trigger {
        Trigger::Ignored => {}
        Trigger::Empty => game.empty_trigger_gesture(),
        Trigger::Fired => game.cancel_hand_gesture(),
    }
    let mut discharge = Discharge {
        trigger,
        impact: None,
        casing_key: None,
    };
    if trigger != Trigger::Fired {
        return discharge;
    }
    let eye = game.view_position();
    let direction = game.view_direction().normalize_or(Vec3::NEG_Z);
    discharge.impact = trace_player_shot(
        world,
        renderer,
        eye,
        direction,
        super::player_model::PLAYER_MODEL_ID,
    );
    if !game.is_horde_guest()
        && game.health_settings().enabled
        && let Some(impact) = discharge.impact.as_ref()
    {
        let item = impact.item_key.and_then(item_identity);
        if let Some(handle) = impact
            .character
            .as_deref()
            .or_else(|| renderer.pistol_static_entity(impact))
            .or(item.as_deref())
            .and_then(|id| game.entities().handle_of(id))
        {
            let _health = game.entities_mut().apply_player_hit(
                handle,
                pistol::DAMAGE_HP,
                DamageTiming::Immediate,
            );
        }
    }
    let side = direction.cross(Vec3::Y).normalize_or(Vec3::X);
    let ejection = eye + side * 0.18 - Vec3::Y * 0.13 + direction * 0.18;
    discharge.casing_key =
        renderer.spawn_pistol_casing(world, ejection, side * 1.45 + Vec3::Y * 0.55);
    discharge
}

pub(in crate::game) fn trace_player_shot(
    world: &mut ItemWorld,
    renderer: &mut Renderer,
    eye: Vec3,
    direction: Vec3,
    source: &str,
) -> Option<crate::engine::render::ShotImpact> {
    let scaled = |distance| direction.mul_add(Vec3::splat(distance), Vec3::ZERO);
    renderer.pistol_impact(eye, scaled(pistol::SHOT_RANGE), source, || {
        scaled(world.pistol_architecture_reach(eye, direction, pistol::SHOT_RANGE))
    })
}

// Use the same action and magazine travel in both views. The camera grip
// follows the bottom edge at rest, while the world grip stays within reach.
pub(in crate::game) fn presentation(
    cycle: f32,
    reload: Option<f32>,
    locked: bool,
    view_floor: Option<f32>,
) -> (ToolViewKind, Vec3, Quat) {
    let progress = reload.unwrap_or_default();
    let ease = |value: f32| {
        let t = value.clamp(0.0, 1.0);
        t * t * (-2.0_f32).mul_add(t, 3.0)
    };
    // Bring the magazine well towards the support hand. Let it take hold
    // before extraction and seat the insert on the actual gameplay cue.
    let turn = ease(progress / 0.25) * ease((1.0 - progress) / 0.25);
    let magazine_down = 0.22
        * ease((progress - 0.16) / 0.20)
        * ease((pistol::INSERT_PROGRESS - progress) / (pistol::INSERT_PROGRESS - 0.36));
    let kind = ToolViewKind::Pistol {
        slide_back: if locked { 0.039 } else { (1.0 - cycle) * 0.039 },
        magazine_down,
    };
    let recoil = (1.0 - cycle).powi(3);
    let (grip, kick) = view_floor.map_or_else(
        || {
            (
                Vec3::new(
                    turn.mul_add(-0.06, 0.15),
                    turn.mul_add(-0.065, -0.15),
                    recoil.mul_add(0.022, turn.mul_add(0.08, -0.51)),
                ),
                0.09,
            )
        },
        |floor| {
            let idle = floor + 0.09;
            (
                Vec3::new(
                    turn.mul_add(-0.042, 0.133),
                    turn.mul_add(0.012 - idle, idle),
                    recoil.mul_add(0.006, turn.mul_add(-0.08, -0.42)),
                ),
                0.036,
            )
        },
    );
    let rotation = Quat::from_euler(
        glam::EulerRot::XYZ,
        turn.mul_add(-0.16, recoil * kick),
        -0.11,
        turn.mul_add(-0.76, -0.035),
    );
    (kind, grip, rotation)
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "Camera-local offsets and visual cycle fractions are bounded."
)]
pub(in crate::game) fn view_pose(
    camera: RenderCamera,
    colour: PlayerColour,
    drawable: DrawableSize,
    state: &MagazineState,
) -> Option<ToolViewPose> {
    let forward = Vec3::new(
        camera.yaw.sin() * camera.pitch.cos(),
        camera.pitch.sin(),
        -camera.yaw.cos() * camera.pitch.cos(),
    );
    let right = forward.cross(camera.up).try_normalize()?;
    let up = right.cross(forward).normalize_or(Vec3::Y);
    let basis = Quat::from_mat3(&Mat3::from_cols(right, up, -forward));
    let fov = crate::engine::render::vertical_fov_for_aspect(
        camera.vertical_fov_degrees,
        drawable.aspect_ratio(),
    );
    let floor = -0.42 * (fov.to_radians() * 0.5).tan();
    let (kind, local, rotation) = presentation(
        state.cycle_progress(),
        state.reload_progress(),
        state.readout().loaded == 0,
        Some(floor),
    );
    Some(ToolViewPose {
        kind,
        grip: camera.position + basis.mul_vec3(local),
        rotation: basis.mul_quat(rotation),
        eye: camera.position,
        arm_tint: colour.linear_rgb(),
    })
}
