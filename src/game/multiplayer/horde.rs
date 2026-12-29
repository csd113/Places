//! The host's Horde run identity and round baseline on the LAN wire.

use crate::engine::entities::horde::{PeerStatus, RoundStatus};
use crate::engine::entity::{EntityFrame, PoseCue};
use crate::engine::game_mode::ZombieHordeSettings;
use crate::engine::level::{MAX_LEVEL_PHYSICS_PROPS, zombie_horde};
use crate::engine::physics::{ItemPose, ItemWorld};
use crate::engine::render::{MAX_CHARACTERS, Renderer};
use crate::game::Game;
use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

const VERSION: u8 = 1;
const SCENE_INTERVAL: Duration = Duration::from_millis(67);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct State {
    version: u8,
    run: NonZeroU64,
    pub(in crate::game) round: u16,
    pub(in crate::game) total: u16,
    defeated: u16,
    stalled: bool,
}

impl State {
    pub(super) const fn valid(self) -> bool {
        self.version == VERSION
            && self.round != 0
            && self.total != 0
            && self.total <= ZombieHordeSettings::MAX_ZOMBIES_PER_ROUND
            && self.defeated <= self.total
    }

    pub(in crate::game) const fn run(self) -> NonZeroU64 {
        self.run
    }

    pub(in crate::game) fn status_label(self, points: u32) -> String {
        crate::game::zombie_horde::round_label(
            RoundStatus {
                number: self.round,
                total: self.total,
                defeated: self.defeated,
                stalled: self.stalled,
            },
            points,
        )
    }
}

#[derive(Default)]
pub(super) struct HostRun {
    run: u64,
    reset_count: Option<u64>,
    published: Option<Instant>,
}

impl HostRun {
    pub(super) fn outgoing(
        &mut self,
        reset_count: u64,
        round: RoundStatus,
        now: Instant,
    ) -> Result<Option<State>, String> {
        if self
            .published
            .is_some_and(|last| now.saturating_duration_since(last) < SCENE_INTERVAL)
        {
            return Ok(None);
        }
        if self.reset_count != Some(reset_count) {
            self.run = self
                .run
                .checked_add(1)
                .ok_or("Horde run counter exhausted")?;
            self.reset_count = Some(reset_count);
        }
        let state = State {
            version: VERSION,
            run: NonZeroU64::new(self.run).ok_or("Horde run counter is missing")?,
            round: round.number,
            total: round.total,
            defeated: round.defeated,
            stalled: round.stalled,
        };
        Ok(Some(state))
    }

    pub(super) const fn sent(&mut self, now: Instant) {
        self.published = Some(now);
    }

    pub(super) const fn request_update(&mut self) {
        self.published = None;
    }

    pub(super) const fn replace_live_world(&mut self) {
        self.reset_count = None;
        self.published = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "clip", rename_all = "snake_case", deny_unknown_fields)]
enum Cue {
    Idle,
    Zombie {
        speed: f32,
        swing: Option<f32>,
        flinch: Option<f32>,
    },
    Clamber {
        progress: f32,
        landing: bool,
    },
    Robot {
        speed: f32,
    },
    RobotSwing {
        progress: f32,
    },
}

impl Cue {
    fn from_pose(pose: Option<PoseCue>) -> Self {
        if let Some(PoseCue::ZombieGait {
            speed_mps,
            swing_progress,
            flinch_progress,
        }) = pose
        {
            Self::Zombie {
                speed: speed_mps,
                swing: swing_progress,
                flinch: flinch_progress,
            }
        } else if let Some(PoseCue::Action { name, progress }) = pose {
            if name == "crowbar_swing" {
                Self::RobotSwing { progress }
            } else {
                Self::Clamber {
                    progress,
                    landing: name == zombie_horde::LAND_CLIP,
                }
            }
        } else if let Some(PoseCue::Gait { name: _, speed_mps }) = pose {
            Self::Robot { speed: speed_mps }
        } else {
            Self::Idle
        }
    }

    fn valid(self) -> bool {
        let normalized = |value: f32| (0.0..=1.0).contains(&value);
        let bounded_speed = |value: f32| (0.0..=100.0).contains(&value);
        match self {
            Self::Idle => true,
            Self::Zombie {
                speed,
                swing,
                flinch,
            } => {
                bounded_speed(speed)
                    && swing.is_none_or(normalized)
                    && flinch.is_none_or(normalized)
            }
            Self::Clamber {
                progress,
                landing: _,
            }
            | Self::RobotSwing { progress } => normalized(progress),
            Self::Robot { speed } => bounded_speed(speed),
        }
    }

    fn pose(self) -> PoseCue {
        match self {
            Self::Idle => PoseCue::Idle,
            Self::Zombie {
                speed,
                swing,
                flinch,
            } => PoseCue::ZombieGait {
                speed_mps: speed,
                swing_progress: swing,
                flinch_progress: flinch,
            },
            Self::Clamber { progress, landing } => PoseCue::Action {
                name: if landing {
                    zombie_horde::LAND_CLIP
                } else {
                    zombie_horde::CLAMBER_CLIP
                }
                .into(),
                progress,
            },
            Self::Robot { speed } => PoseCue::Gait {
                name: if speed > 0.01 {
                    "pistol_walk"
                } else {
                    "pistol_idle"
                }
                .into(),
                speed_mps: speed,
            },
            Self::RobotSwing { progress } => PoseCue::Action {
                name: "crowbar_swing".into(),
                progress,
            },
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Actor {
    id: String,
    robot: bool,
    position: [f32; 3],
    yaw: f32,
    cue: Cue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<Box<super::scene::SceneActor>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rounds: Option<u8>,
}

impl Actor {
    fn valid(&self) -> bool {
        let prefix = if self.robot {
            "horde:robot:"
        } else {
            "horde:zombie:"
        };
        let id_valid = self.id.strip_prefix(prefix).is_some_and(|numeric| {
            numeric.split_once(':').map_or_else(
                || !self.robot && canonical_id(numeric),
                |(serial, suffix)| {
                    canonical_id(serial) && canonical_id(suffix) && (self.robot || suffix != "0")
                },
            )
        });
        id_valid
            && self
                .body
                .as_ref()
                .is_none_or(|body| self.rounds.is_none() && body.valid_body(&self.id))
            && self
                .rounds
                .is_none_or(|rounds| self.robot && (1..=100).contains(&rounds))
            && finite_position(self.position)
            && self.yaw.abs() <= 360.0
            && self.cue.valid()
    }

    fn frame(&self) -> EntityFrame {
        if let Some(body) = &self.body {
            return body.to_frame();
        }
        EntityFrame {
            instance_id: self.id.clone(),
            transform: Some((Vec3::from_array(self.position), self.yaw.to_radians())),
            rigid_transform: None,
            cue: Some(self.cue.pose()),
            head_target: None,
            opacity: 1.0,
            shadow_only: false,
            glow: None,
            balloon: None,
        }
    }
}

fn canonical_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 20
        && (id.len() == 1 || !id.starts_with('0'))
        && id.bytes().all(|byte| byte.is_ascii_digit())
        && id.parse::<u64>().is_ok()
}

fn finite_position(position: [f32; 3]) -> bool {
    position.into_iter().all(|axis| axis.abs() <= 100_000.0)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LooseMount {
    position: [f32; 3],
    rotation: [f32; 4],
}

impl LooseMount {
    fn valid(&self) -> bool {
        finite_position(self.position) && Quat::from_array(self.rotation).is_normalized()
    }

    const fn pose(&self) -> ItemPose {
        ItemPose {
            position: Vec3::from_array(self.position),
            rotation: Quat::from_array(self.rotation),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Board {
    key: u64,
    loose: Option<LooseMount>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Teammate {
    connection: u64,
    name: super::PlayerName,
    colour: crate::game::player_colour::PlayerColour,
    pose: Option<super::Pose>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wave: Option<u32>,
}

/// Local hit retained until the host confirms the buying guest's request.
pub(in crate::game) struct PendingDoor {
    pub request: NonZeroU64,
    pub sent: Instant,
    pub slot: usize,
    pub point: Vec3,
}

/// One complete projection of the lived-in Horde map, independent of the
/// reliable object and fixture baselines. A newer snapshot can replace it whole.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct Scene {
    // Consecutive draws of the same relay snapshot do not refresh its poses.
    #[serde(skip, default = "Instant::now")]
    received: Instant,
    #[serde(skip)]
    robot_shot: Option<Instant>,
    pub(in crate::game) state: State,
    pub(in crate::game) peer: PeerStatus,
    actors: Vec<Actor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    teammates: Vec<Teammate>,
    boards: Vec<Board>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    doors: Vec<crate::engine::door::Checkpoint>,
}

impl Scene {
    pub(in crate::game) fn sample(
        state: State,
        peer: PeerStatus,
        game: &Game,
        items: &ItemWorld,
        renderer: &Renderer,
        others: &[super::GuestLink],
        member: &str,
    ) -> Self {
        let mut actors: Vec<_> = game
            .entities()
            .horde_actors()
            .map(|(id, robot, position, yaw, pose)| Actor {
                id: id.into(),
                robot,
                position: position.to_array(),
                yaw: yaw.rem_euclid(360.0),
                cue: Cue::from_pose(pose),
                rounds: game.entities().live_robot_rounds(id),
                body: renderer.character_physical_pose(id).map(|physical| {
                    Box::new(super::scene::SceneActor::body(
                        game.entities(),
                        id,
                        physical,
                    ))
                }),
            })
            .collect();
        actors.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        let boards = game
            .barricades
            .board_keys()
            .map(|key| Board {
                key,
                loose: items.loose_mount_pose(key).map(|pose| LooseMount {
                    position: pose.position.to_array(),
                    rotation: pose.rotation.to_array(),
                }),
            })
            .collect();
        Self {
            received: Instant::now(),
            robot_shot: None,
            state,
            peer,
            actors,
            teammates: others
                .iter()
                .filter(|link| link.delivery.guest.as_deref() == Some(member))
                .filter_map(|link| {
                    let teammate = link.presence.peer.as_ref()?;
                    let current = link
                        .session
                        .as_ref()?
                        .peer_pose(member)
                        .filter(|pose| pose.received.elapsed() < Duration::from_millis(750));
                    Some(Teammate {
                        connection: link.delivery.connection,
                        name: teammate.name.clone(),
                        colour: teammate.remote_colour,
                        wave: current
                            .as_ref()
                            .and_then(|pose| link.presence.wave_to_relay(pose)),
                        pose: current.map(|p| p.pose),
                    })
                })
                .collect(),
            boards,
            doors: if game
                .doors()
                .iter()
                .any(|door| door.def.horde_price.is_some())
            {
                game.doors().checkpoint()
            } else {
                Vec::new()
            },
        }
    }

    pub(super) fn simplify_bodies(&mut self, include_robots: bool) {
        for actor in &mut self.actors {
            if (include_robots || !actor.robot)
                && let Some(body) = &mut actor.body
            {
                let _simplified = body.use_downed_fallback();
            }
        }
    }

    pub(super) fn valid(&self) -> bool {
        self.state.valid()
            && self.doors.len() <= super::scene::MAX_SCENE_DOORS
            && self.peer.ammo.mode == crate::engine::rules::pistol::AmmoMode::Off
            && self.peer.ammo.loaded <= crate::engine::rules::pistol::MAGAZINE
            && self.peer.ammo.reserve <= crate::engine::rules::pistol::HORDE_RESERVE
            && self.teammates.len() <= 2
            && self.teammates.iter().all(|peer| {
                peer.connection != 0
                    && peer.pose.is_none_or(super::Pose::valid)
                    && peer
                        .wave
                        .is_none_or(|serial| serial != 0 && peer.pose.is_some())
            })
            && self
                .teammates
                .windows(2)
                .all(|pair| pair.first().map(|p| p.connection) != pair.last().map(|p| p.connection))
            && self.actors.len().saturating_add(self.teammates.len())
                <= MAX_CHARACTERS.saturating_sub(2)
            && self.boards.len() <= MAX_LEVEL_PHYSICS_PROPS
            && self.actors.iter().all(Actor::valid)
            && self
                .actors
                .iter()
                .zip(self.actors.iter().skip(1))
                .all(|(a, b)| a.id < b.id)
            && self
                .boards
                .iter()
                .all(|board| board.loose.as_ref().is_none_or(LooseMount::valid))
    }

    pub(in crate::game) fn sync_guests(
        &self,
        host: &super::play::Peer,
        links: &mut [super::GuestLink],
        renderer: &mut Renderer,
        game: &crate::game::Game,
        waves_active: bool,
        delta: f32,
    ) {
        for (index, link) in links.iter_mut().enumerate() {
            let Some(guest) = self.teammates.get(index) else {
                if link.presence.peer.is_some() {
                    link.presence.clear(renderer);
                }
                continue;
            };
            if link.presence.relay_id != Some(guest.connection) {
                link.presence.clear(renderer);
                link.presence.relay_id = Some(guest.connection);
                link.presence.peer = Some(super::play::Peer {
                    name: guest.name.clone(),
                    remote_colour: guest.colour,
                    local_colour: host.local_colour,
                    source: host.source.clone(),
                });
            }
            let pose = guest.pose.map(|pose| super::PeerPose {
                member: String::new(),
                pose,
                received: self.received,
                actor: super::wave::Actor {
                    visit: 0,
                    reset: guest.connection,
                },
            });
            link.presence.sync_avatar(
                renderer,
                pose,
                super::WaveSource::Relayed(guest.wave),
                game,
                waves_active,
                delta,
            );
        }
    }

    pub(in crate::game) fn active_robot(&self) -> Option<(&str, f32)> {
        let actor = self.actors.iter().find(|actor| actor.rounds.is_some())?;
        let age = self
            .robot_shot
            .map_or(crate::engine::rules::pistol::CYCLE_SECONDS, |shot| {
                shot.elapsed().as_secs_f32()
            });
        Some((&actor.id, age))
    }

    pub(in crate::game) fn append_frames(&self, frames: &mut Vec<EntityFrame>) {
        frames.extend(self.actors.iter().map(Actor::frame));
    }

    pub(in crate::game) fn actor_position(&self, id: &str) -> Option<Vec3> {
        self.actor(id).map(|actor| Vec3::from_array(actor.position))
    }

    fn actor(&self, id: &str) -> Option<&Actor> {
        let index = self
            .actors
            .binary_search_by(|actor| actor.id.as_str().cmp(id))
            .ok()?;
        self.actors.get(index)
    }

    pub(in crate::game) fn apply(
        &mut self,
        previous: Option<&Self>,
        game: &mut Game,
        items: &mut ItemWorld,
        renderer: &mut Renderer,
    ) -> Result<(), String> {
        if !game
            .barricades
            .board_keys()
            .eq(self.boards.iter().map(|board| board.key))
        {
            return Err("The host sent a different Zombie Horde barricade layout".into());
        }
        game.entities_mut().restore_horde_doors(&self.doors)?;
        if let Some(prior) = previous {
            let replaced = prior.state.run() != self.state.run();
            for old in &prior.actors {
                if replaced || self.actor(&old.id).is_none() {
                    let _removed = renderer.despawn_runtime_character(&old.id);
                }
            }
        }
        for actor in &self.actors {
            if let Some(old) = previous.filter(|old| old.state.run() == self.state.run())
                && let Some(prior) = old.actor(&actor.id)
            {
                // The host has already spent the round. Keep its first arrival
                // across snapshots without replaying a shot on join or reset.
                if let (Some(rounds), Some(last)) = (actor.rounds, prior.rounds) {
                    self.robot_shot = if rounds < last {
                        Some(self.received)
                    } else {
                        old.robot_shot
                    };
                }
                continue;
            }
            renderer.spawn_runtime_character(
                &actor.id,
                zombie_horde::ZOMBIE_MODEL,
                actor.position,
                actor.yaw,
                1.0,
            )?;
            let texture = if actor.robot {
                zombie_horde::ROBOT_TEXTURE
            } else {
                zombie_horde::ZOMBIE_TEXTURE
            };
            if let Err(error) = renderer.set_runtime_character_texture(&actor.id, Some(texture)) {
                let _removed = renderer.despawn_runtime_character(&actor.id);
                return Err(error);
            }
        }
        for board in &self.boards {
            if !items.apply_mount_replica(board.key, board.loose.as_ref().map(LooseMount::pose)) {
                return Err("Could not apply authoritative Zombie Horde board state".into());
            }
        }
        Ok(())
    }

    pub(in crate::game) fn clear_visuals(&self, renderer: &mut Renderer) {
        for actor in &self.actors {
            let _removed = renderer.despawn_runtime_character(&actor.id);
        }
    }

    pub(in crate::game) fn diagnostic(&self) -> serde_json::Value {
        serde_json::json!({
            "run": self.state.run(), "round": self.state.round,
            "spawn_total": self.state.total, "killed": self.state.defeated,
            "player_points": self.peer.points, "purchase": self.peer.notice.map(crate::engine::entities::horde::PurchaseNotice::message),
            "peer_ammo": self.peer.ammo, "peer_health": self.peer.health, "request": self.peer.request,
            "zombies": self.actors.iter().filter(|actor| !actor.robot && actor.body.is_none()).collect::<Vec<_>>(),
            "robot": self.actors.iter().find(|actor| actor.rounds.is_some()),
            "zombie_bodies":self.actors.iter().filter(|actor|!actor.robot && actor.body.is_some()).map(|actor|&actor.id).collect::<Vec<_>>(),
            "robot_bodies":self.actors.iter().filter(|actor|actor.robot && actor.body.is_some()).map(|actor|&actor.id).collect::<Vec<_>>(),
            "other_guests": self.teammates,
            "boards": self.boards,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::game) enum Action {
    Pistol,
    Crowbar,
    Reload,
    CancelReload,
    Purchase,
    Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct Intent {
    pub(in crate::game) run: NonZeroU64,
    pub(in crate::game) sequence: NonZeroU64,
    pub(in crate::game) action: Action,
    pub(in crate::game) aim: super::shared_world::Aim,
}

impl HostRun {
    pub(super) fn matches(&self, reset_count: u64, run: NonZeroU64) -> bool {
        self.reset_count == Some(reset_count) && self.run == run.get()
    }
}
