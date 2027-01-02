//! Remote avatar synchronization, recent chat and visit state.

use super::play::{ChatText, Peer, PeerPose, Pose};
use super::wave::{Actor, PeerWave};
use crate::engine::package::world::PackageRevision;
use crate::engine::render::Renderer;
use crate::engine::scene::PlayerWave;
use crate::game::Game;
use crate::game::player_colour::PlayerColour;
use crate::game::player_model::{MannequinFit, world_tool::WorldTool};
use glam::{Quat, Vec3};
use sdl3::keyboard::Keycode;
use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

pub(in crate::game) const MODEL: &str = "@multiplayer-peer";
const CHAT_LINES: usize = 5;
pub(in crate::game) const CHAT_WIDTH: usize = 38;
const CHAT_COOLDOWN: Duration = Duration::from_millis(350);
const STALE_POSE: Duration = Duration::from_millis(750);

pub(in crate::game) enum WaveSource {
    Direct(Option<PeerWave>),
    Relayed(Option<u32>),
}

#[derive(Default)]
pub(in crate::game) struct Presence {
    index: u8,
    pub(super) relay_id: Option<u64>,
    pub(in crate::game) peer: Option<Peer>,
    pub(in crate::game) draft: Option<String>,
    /// Load generation and regroup approval. The old visit stays settled until commit.
    pub(in crate::game) travel: Option<(u64, bool)>,
    pub(in crate::game) regroup: RegroupRequest,
    pub(in crate::game) roster: Option<Keycode>,
    last_message: Option<Instant>,
    messages: VecDeque<ChatLine>,
    avatar: Option<Avatar>,
    tool: WorldTool,
    remote_flashlight: Option<crate::engine::render::Flashlight>,
    wave_view_reset: Option<u64>,
    wave_serial: u32,
    accepted_wave: Option<PeerWave>,
    avatar_frame_at: Option<Instant>,
    spawn_failed: bool,
    name_visible: bool,
}

#[derive(Default, PartialEq, Eq)]
pub(in crate::game) enum RegroupRequest {
    #[default]
    Idle,
    Waiting,
    Dismissed,
    Declining,
}

pub(in crate::game) struct ChatLine {
    text: String,
    pub(in crate::game) wrapped: Vec<String>,
    pub(in crate::game) when: Instant,
}

/// Borrow the information used by the overlay without exposing avatar or delivery state.
pub(in crate::game) struct PresenceView<'a> {
    pub draft: Option<&'a str>,
    pub messages: &'a VecDeque<ChatLine>,
    pub peer: Option<(&'a str, &'a str)>,
    pub avatar_feet: Option<Vec3>,
    pub model: &'static str,
}

impl Presence {
    pub(in crate::game) fn view(&self) -> PresenceView<'_> {
        PresenceView {
            draft: self.draft.as_deref(),
            messages: &self.messages,
            peer: self
                .peer
                .as_ref()
                .map(|peer| (peer.name.as_str(), peer.source.entry.name.as_str())),
            avatar_feet: self.avatar.as_ref().map(|avatar| avatar.feet),
            model: self.model(),
        }
    }

    pub(in crate::game) const fn mark_name_visible(&mut self) {
        self.name_visible = true;
    }
}

struct Avatar {
    fit: MannequinFit,
    feet: Vec3,
    yaw: f32,
    actor: Actor,
}

impl Presence {
    pub(super) fn with_index(index: u8) -> Self {
        Self {
            index,
            ..Self::default()
        }
    }
    pub(in crate::game) const fn model(&self) -> &'static str {
        match self.index {
            1 => "@multiplayer-peer-2",
            2 => "@multiplayer-peer-3",
            _ => MODEL,
        }
    }
    pub(in crate::game) const fn has_avatar(&self) -> bool {
        self.avatar.is_some()
    }

    pub(in crate::game) fn source(&self) -> Option<&super::package::SourceMap> {
        self.peer.as_ref().map(|peer| &peer.source)
    }

    pub(in crate::game) fn matches_world(&self, path: &Path, revision: &PackageRevision) -> bool {
        self.peer.as_ref().is_some_and(|peer| {
            peer.source.entry.path == path && peer.source.revision.same_archive(revision)
        })
    }

    pub(in crate::game) fn clear(&mut self, renderer: &mut Renderer) {
        self.remove_avatar(renderer);
        *self = Self::with_index(self.index);
    }

    #[must_use]
    pub(in crate::game) const fn remote_flashlight(
        &self,
    ) -> Option<crate::engine::render::Flashlight> {
        self.remote_flashlight
    }

    /// The shared animator has published this frame's grip by this point.
    pub(in crate::game) fn sync_tool(&mut self, renderer: &mut Renderer) {
        if self.avatar.is_none() {
            self.tool.clear(renderer);
            return;
        }
        self.tool.sync(renderer, self.model(), Some(self.index));
    }

    pub(in crate::game) fn local_colour(&self, saved: PlayerColour) -> PlayerColour {
        self.peer.as_ref().map_or(saved, |peer| peer.local_colour)
    }

    pub(in crate::game) fn can_send_chat(&self) -> bool {
        self.last_message
            .is_none_or(|last| last.elapsed() >= CHAT_COOLDOWN)
    }

    pub(in crate::game) fn chat_sent(&mut self, text: &str) {
        self.last_message = Some(Instant::now());
        self.push_chat("You", text);
    }

    pub(in crate::game) fn chat_received(&mut self, text: &ChatText) {
        if let Some(peer) = &self.peer {
            let sender = peer.name.as_str().to_owned();
            self.push_chat(&sender, text.as_str());
        }
    }

    fn push_chat(&mut self, sender: &str, body: &str) {
        if self.messages.len() >= CHAT_LINES {
            drop(self.messages.pop_front());
        }
        let text = format!("{sender}: {body}");
        let wrapped = wrap_chat(&text, sender.len().saturating_add(1));
        self.messages.push_back(ChatLine {
            wrapped,
            text,
            when: Instant::now(),
        });
    }

    // Only forward an already validated, still-fresh cue for this actor.
    // Its echo ticket and visit numbers belong to the original link.
    pub(super) fn wave_to_relay(&self, current: &PeerPose) -> Option<u32> {
        self.accepted_wave
            .as_ref()?
            .matches(current)
            .then_some(self.wave_serial)
    }

    pub(in crate::game) fn sync_avatar(
        &mut self,
        renderer: &mut Renderer,
        pose: Option<PeerPose>,
        wave: WaveSource,
        game: &Game,
        waves_active: bool,
        delta: f32,
    ) {
        let model = self.model();
        self.name_visible = false;
        let Some((peer, current)) = self.peer.as_ref().zip(pose) else {
            self.remove_avatar(renderer);
            self.remote_flashlight = None;
            return;
        };
        let reset = game.reset_count();
        // A pause or reset must retire the wave even while the peer pose is stale.
        let reset_changed = self
            .wave_view_reset
            .replace(reset)
            .is_some_and(|old| old != reset);
        // Consume each relayed edge once, including while this view is
        // paused. A repeated Horde snapshot must never restart a wave.
        let start_wave = match wave {
            WaveSource::Direct(cue) => {
                if let Some(valid) = cue.filter(|w| w.matches(&current)) {
                    self.wave_serial = self.wave_serial.saturating_add(1);
                    self.accepted_wave = Some(valid);
                    true
                } else {
                    false
                }
            }
            WaveSource::Relayed(Some(serial)) if serial > self.wave_serial => {
                self.wave_serial = serial;
                !reset_changed
            }
            WaveSource::Relayed(_) => false,
        };
        if reset_changed {
            self.accepted_wave = None;
        }
        if self.avatar.is_some() && (reset_changed || !waves_active) {
            let _cancelled = renderer.set_player_wave(self.model(), PlayerWave::Cancel);
        }
        // A hitch is not a departure. Hold only an existing same-visit avatar
        // until a fresh sample, travel or session teardown.
        if current.received.elapsed() >= STALE_POSE {
            if self
                .avatar
                .as_ref()
                .is_some_and(|avatar| avatar.actor == current.actor)
            {
                let _paused = renderer.set_runtime_character_frame_delta(self.model(), 0.0);
            } else {
                self.remove_avatar(renderer);
            }
            self.remote_flashlight = None;
            self.avatar_frame_at = None;
            return;
        }
        let colour = peer.remote_colour;
        self.remote_flashlight = current
            .pose
            .flashlight()
            .then(|| remote_flashlight(current.pose));
        let now = Instant::now();
        let frame_time = self
            .avatar_frame_at
            .replace(now)
            .map_or(Duration::ZERO, |previous| now.duration_since(previous));
        if !self
            .avatar
            .as_mut()
            .is_some_and(|avatar| avatar.update(renderer, &current, delta, model))
        {
            self.avatar = None;
            if !self.spawn_failed {
                match Avatar::spawn(renderer, &current, colour, model) {
                    Ok(avatar) => self.avatar = Some(avatar),
                    Err(error) => {
                        self.spawn_failed = true;
                        crate::engine::logging::warn_once("multiplayer-avatar", error);
                    }
                }
            }
        }
        if let Some(avatar) = &mut self.avatar {
            let hands = current.pose.hands;
            let _posed =
                renderer.set_runtime_character_locomotion(model, current.pose.locomotion());
            let _frame_delta = renderer.set_runtime_character_frame_delta(model, delta);
            let eye_height = current.pose.eye().y - current.pose.feet().y;
            let eye = avatar.feet.with_y(avatar.feet.y + eye_height);
            let mut targets = hands.presentation(
                current.pose.tool(),
                eye,
                current.pose.view_direction(),
                game,
                false,
            );
            // Finish an observed gesture without advancing the paused body.
            if delta <= 0.0 {
                targets.background_step = frame_time.as_secs_f32().min(0.1);
            }
            let _applied = renderer.set_player_hands(model, &targets);
            if waves_active {
                let started = start_wave && MannequinFit::wave(renderer, model);
                // A background Playing window still presents a live peer.
                // Keep only the wave clock moving while its game clock is stopped.
                if delta <= 0.0 && !started {
                    let _clock =
                        renderer.set_player_wave(self.model(), PlayerWave::Background(frame_time));
                }
            }
        }
    }

    fn remove_avatar(&mut self, renderer: &mut Renderer) {
        if self.avatar.take().is_some() {
            let _removed = renderer.despawn_runtime_character(self.model());
        }
        self.tool.clear(renderer);
        self.accepted_wave = None;
        self.remote_flashlight = None;
        self.spawn_failed = false;
        self.name_visible = false;
        self.avatar_frame_at = None;
    }

    pub(in crate::game) fn snapshot(&self) -> serde_json::Value {
        let messages: Vec<&str> = self
            .messages
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        serde_json::json!({
            "peer": self.peer.as_ref().map(|peer| peer.name.as_str()),
            "local_colour": self.peer.as_ref().map(|peer| peer.local_colour),
            "remote_colour": self.peer.as_ref().map(|peer| peer.remote_colour),
            "remote_feet": self.avatar.as_ref().map(|avatar| avatar.feet),
            "name_visible": self.name_visible,
            "chat": messages,
            "roster_visible": self.roster.is_some(),
        })
    }
}

impl Avatar {
    fn spawn(
        renderer: &mut Renderer,
        current: &PeerPose,
        colour: PlayerColour,
        model: &str,
    ) -> Result<Self, String> {
        let feet = current.pose.feet();
        let yaw = current.pose.yaw();
        let fit = MannequinFit::spawn(renderer, model, feet, yaw)?;
        if !renderer.set_runtime_character_tint(model, colour.linear_rgb()) {
            let _removed = renderer.despawn_runtime_character(model);
            return Err("The multiplayer mannequin colour could not be applied".into());
        }
        Ok(Self {
            fit,
            feet,
            yaw,
            actor: current.actor,
        })
    }

    fn update(
        &mut self,
        renderer: &mut Renderer,
        current: &PeerPose,
        delta: f32,
        model: &str,
    ) -> bool {
        if self.actor != current.actor {
            self.actor = current.actor;
            let _cancelled = renderer.set_player_wave(model, PlayerWave::Cancel);
        }
        let target = current.pose.feet();
        let weight = if self.feet.distance_squared(target) > 9.0 {
            1.0
        } else {
            (delta * 22.0).clamp(0.0, 1.0)
        };
        self.feet = self.feet.lerp(target, weight);
        self.yaw = current.pose.yaw();
        let (position, facing) = self.fit.world_pose(self.feet, self.yaw);
        let rotation = Quat::from_rotation_y(facing);
        renderer.set_runtime_character_pose(model, position.to_array(), rotation.to_array())
    }
}

fn remote_flashlight(pose: Pose) -> crate::engine::render::Flashlight {
    let eye = pose.eye();
    let direction = pose.view_direction();
    let right = Vec3::new(pose.yaw().cos(), 0.0, pose.yaw().sin());
    crate::engine::lighting::flashlight::camera_attached_light(eye, direction, right, |_, _| 1.0)
}

/// Wrap the validated ASCII chat line, preferring spaces when its width
/// budget can still hold the whole message and its sender.
pub(super) fn wrap_chat(text: &str, sender_bytes: usize) -> Vec<String> {
    let line_count = text.len().div_ceil(CHAT_WIDTH);
    let mut lines = Vec::with_capacity(line_count);
    let mut remaining = text;
    for index in 1..line_count {
        let hard_cut = CHAT_WIDTH;
        let following_capacity = line_count.saturating_sub(index).saturating_mul(CHAT_WIDTH);
        let mut minimum = remaining.len().saturating_sub(following_capacity);
        if index == 1 {
            minimum = minimum.max(sender_bytes);
        }
        let cut = remaining
            .get(..hard_cut)
            .and_then(|prefix| prefix.rfind(' '))
            .map(|space| space.saturating_add(1))
            .filter(|position| *position >= minimum)
            .unwrap_or(hard_cut);
        let Some((line, rest)) = remaining.split_at_checked(cut) else {
            break;
        };
        lines.push(line.to_owned());
        remaining = rest;
    }
    lines.push(remaining.to_owned());
    lines
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Teammate {
    connection: u64,
    name: super::PlayerName,
    colour: crate::game::player_colour::PlayerColour,
    pose: Option<super::Pose>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wave: Option<u32>,
}

/// The other settled guests visible to one recipient of a host scene.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub(in crate::game) struct Companions(Vec<Teammate>);

impl Companions {
    pub(in crate::game) fn sample(others: &[super::GuestLink], member: &str) -> Self {
        Self(
            others
                .iter()
                .filter(|link| link.delivery.guest.as_deref() == Some(member))
                .filter_map(|link| {
                    let teammate = link.presence.peer.as_ref()?;
                    let current = link
                        .session
                        .as_ref()?
                        .peer_pose(member)
                        .filter(|pose| pose.received.elapsed() < STALE_POSE);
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
        )
    }

    pub(super) const fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn valid(&self) -> bool {
        self.0.len() <= 2
            && self.0.iter().all(|peer| {
                peer.connection != 0
                    && peer.pose.is_none_or(super::Pose::valid)
                    && peer
                        .wave
                        .is_none_or(|serial| serial != 0 && peer.pose.is_some())
            })
            && self
                .0
                .windows(2)
                .all(|pair| pair.first().map(|p| p.connection) != pair.last().map(|p| p.connection))
    }

    pub(in crate::game) fn sync_guests(
        &self,
        host: (&Peer, Instant),
        links: &mut [super::GuestLink],
        renderer: &mut Renderer,
        game: &crate::game::Game,
        waves_active: bool,
        delta: f32,
    ) {
        let (profile, received) = host;
        for (index, link) in links.iter_mut().enumerate() {
            let Some(guest) = self.0.get(index) else {
                if link.presence.peer.is_some() {
                    link.presence.clear(renderer);
                }
                continue;
            };
            if link.presence.relay_id != Some(guest.connection) {
                link.presence.clear(renderer);
                link.presence.relay_id = Some(guest.connection);
                link.presence.peer = Some(Peer {
                    name: guest.name.clone(),
                    remote_colour: guest.colour,
                    local_colour: profile.local_colour,
                    source: profile.source.clone(),
                });
            }
            let pose = guest.pose.map(|pose| PeerPose {
                member: String::new(),
                pose,
                received,
                actor: Actor {
                    visit: 0,
                    reset: guest.connection,
                },
            });
            link.presence.sync_avatar(
                renderer,
                pose,
                WaveSource::Relayed(guest.wave),
                game,
                waves_active,
                delta,
            );
        }
    }
}
