//! Session-only presentation of the remote mannequin and recent chat.

use super::play::{ChatText, Peer, PeerPose, PeerVisit, Pose};
use super::session::Role;
use super::wave::{Actor, PeerWave};
use crate::engine::collision::{PLAYER_HEIGHT, ray_aabb_entry};
use crate::engine::interact::clear_line_of_sight_indexed;
use crate::engine::package::world::PackageRevision;
use crate::engine::physics::ItemWorld;
use crate::engine::render::{DrawableSize, RenderCamera, Renderer, Vertex};
use crate::engine::scene::PlayerWave;
use crate::game::player_colour::PlayerColour;
use crate::game::player_model::{MannequinFit, world_tool::WorldTool};
use crate::game::{Game, settings::KeyBindings, ui, world_labels};
use glam::{Quat, Vec3};
use sdl3::keyboard::Keycode;
use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

pub(in crate::game) const MODEL: &str = "@multiplayer-peer";
const CHAT_LINES: usize = 5;
const CHAT_VISIBLE: Duration = Duration::from_secs(9);
const CHAT_WIDTH: usize = 38;
const CHAT_STEP: f32 = 8.0;
const CHAT_SCALE: f32 = 0.7;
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

struct ChatLine {
    text: String,
    wrapped: Vec<String>,
    when: Instant,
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

    pub(in crate::game) fn draw_chat(&self, vertices: &mut Vec<Vertex>) {
        let mut y = 216.0;
        if let Some(text) = &self.draft {
            let draft = format!("Say: {text}_");
            for bytes in draft.as_bytes().chunks(CHAT_WIDTH).rev() {
                if let Ok(line) = std::str::from_utf8(bytes) {
                    chat_line(vertices, line, y, [1.0; 3]);
                    y -= CHAT_STEP;
                }
            }
            y -= 4.0;
        }
        let mut remaining = if self.draft.is_some() { usize::MAX } else { 6 };
        for message in self
            .messages
            .iter()
            .rev()
            .filter(|message| self.draft.is_some() || message.when.elapsed() < CHAT_VISIBLE)
        {
            if message.wrapped.len() > remaining {
                break;
            }
            for line in message.wrapped.iter().rev() {
                chat_line(vertices, line, y, [0.96, 0.94, 0.83]);
                y -= CHAT_STEP;
            }
            remaining = remaining.saturating_sub(message.wrapped.len());
        }
    }

    pub(in crate::game) fn draw_roster(
        &self,
        vertices: &mut Vec<Vertex>,
        local_name: &str,
        map: (&str, &str),
        role: Role,
        squad: Option<&[super::GuestLink]>,
        visit: Option<&PeerVisit>,
    ) {
        const LEFT: f32 = 230.0;
        const RIGHT: f32 = 468.0;
        const TEXT: [f32; 3] = [1.0, 0.95, 0.84];
        const MUTED: [f32; 3] = [0.72, 0.71, 0.65];
        let (title, member) = map;
        let mut companions = squad
            .into_iter()
            .flatten()
            .filter_map(|link| link.presence.peer.as_ref());
        let count = 1_usize
            .saturating_add(usize::from(self.peer.is_some()))
            .saturating_add(companions.clone().count());
        let capacity = if squad.is_some() { 4_u8 } else { 2_u8 };
        let here = if visit.is_some_and(|peer| !peer.is_here(member)) {
            "   1 here"
        } else {
            ""
        };
        let bottom = match count {
            4 => 139.0,
            3 => 117.0,
            2 => 95.0,
            _ => 73.0,
        };
        ui::add_rect_rgba(
            vertices,
            LEFT,
            11.0,
            RIGHT,
            bottom,
            [0.07, 0.067, 0.057, 0.96],
        );
        ui::draw_text(
            vertices,
            "LOCAL MULTIPLAYER",
            240.0,
            19.0,
            0.875,
            [1.0, 0.86, 0.25],
        );
        ui::draw_text(
            vertices,
            &format!("{count}/{capacity} players{here}"),
            240.0,
            31.0,
            0.75,
            MUTED,
        );
        ui::add_rect(
            vertices,
            240.0,
            42.0,
            RIGHT - 10.0,
            43.0,
            [0.25, 0.24, 0.19],
        );
        roster_row(
            vertices,
            local_name,
            if role == Role::Host {
                "Host / You"
            } else {
                "You"
            },
            &super::protocol::map_display_name(title),
            48.0,
            TEXT,
            MUTED,
        );
        if let Some(peer) = &self.peer {
            let peer_title = visit.map_or(peer.source.entry.name.as_str(), PeerVisit::title);
            let label = if role == Role::Guest { "Host" } else { "" };
            roster_row(
                vertices,
                peer.name.as_str(),
                label,
                peer_title,
                70.0,
                TEXT,
                MUTED,
            );
        }
        for (peer, y) in companions.by_ref().zip([92.0, 114.0]) {
            roster_row(vertices, peer.name.as_str(), "", title, y, TEXT, MUTED);
        }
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

    pub(in crate::game) fn draw_name(
        &mut self,
        vertices: &mut Vec<Vertex>,
        camera: RenderCamera,
        drawable: DrawableSize,
        game: &Game,
        renderer: &Renderer,
        items: &ItemWorld,
    ) {
        let Some((peer, avatar)) = self.peer.as_ref().zip(self.avatar.as_ref()) else {
            return;
        };
        let Some(head) = renderer
            .character_socket_transform(self.model(), "head")
            .map(|socket| socket.w_axis.truncate())
        else {
            return;
        };
        let Some((direction, distance)) = aimed_at_avatar(camera, avatar.feet, head.y) else {
            return;
        };
        if items
            .first_body_hit(camera.position, direction, distance)
            .is_some()
        {
            return;
        }
        let aim = direction.mul_add(Vec3::splat(distance), camera.position);
        let anchor = Vec3::new(head.x, head.y + 0.25, head.z);
        let (projection, _) = camera.view_projection(drawable);
        if let Some((x, y)) = world_labels::project_to_reference(projection, drawable, anchor)
            && [aim, anchor].into_iter().all(|point| {
                clear_line_of_sight_indexed(
                    camera.position,
                    point,
                    None,
                    None,
                    game.collision_index(),
                    game.walls(),
                    game.door_colliders(),
                )
            })
        {
            let crown = Vec3::new(head.x, head.y + 0.12, head.z);
            let crown_y = world_labels::project_to_reference(projection, drawable, crown)
                .map_or(y, |(_, height)| height);
            let top = (y - 4.0).min(crown_y - 13.0);
            if top >= 6.0 {
                world_labels::draw_world_label(vertices, peer.name.as_str(), x, top);
                self.name_visible = true;
            }
        }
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

fn aimed_at_avatar(camera: RenderCamera, feet: Vec3, head_y: f32) -> Option<(Vec3, f32)> {
    let (sin_pitch, cos_pitch) = camera.pitch.sin_cos();
    let (sin_yaw, cos_yaw) = camera.yaw.sin_cos();
    let forward = Vec3::new(sin_yaw * cos_pitch, sin_pitch, -cos_yaw * cos_pitch);
    let lower = [feet.x - 0.28, feet.y, feet.z - 0.28];
    let upper = [
        feet.x + 0.28,
        (head_y + 0.12).clamp(feet.y + 0.7, feet.y + PLAYER_HEIGHT),
        feet.z + 0.28,
    ];
    let distance = ray_aabb_entry(camera.position, forward, lower, upper)
        .filter(|hit| (0.1..=4.0).contains(hit))?;
    Some((forward, distance))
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

fn chat_line(vertices: &mut Vec<Vertex>, text: &str, y: f32, colour: [f32; 3]) {
    const LEFT: f32 = 9.0;
    let right = ui::text_width(text, CHAT_SCALE) + LEFT + 7.0;
    ui::add_rect_rgba(
        vertices,
        LEFT,
        y - 1.0,
        right,
        y + 7.0,
        [0.04, 0.04, 0.035, 0.88],
    );
    ui::draw_text(vertices, text, LEFT + 3.0, y, CHAT_SCALE, colour);
}

fn roster_row(
    vertices: &mut Vec<Vertex>,
    name: &str,
    role: &str,
    title: &str,
    y: f32,
    text: [f32; 3],
    muted: [f32; 3],
) {
    ui::draw_text(vertices, name, 240.0, y, 0.75, text);
    ui::draw_text(
        vertices,
        role,
        458.0 - ui::text_width(role, 0.7),
        y,
        0.7,
        muted,
    );
    ui::draw_text(
        vertices,
        &ui::fit_middle(title, 37),
        240.0,
        y + 10.0,
        0.72,
        muted,
    );
}

pub(in crate::game) fn roster_key(bindings: &KeyBindings) -> (Keycode, &'static str) {
    // There are more eligible keys than bindable actions, and none of the
    // fallbacks are shell, chat or tool shortcuts during gameplay.
    const KEYS: [(Keycode, &str); 15] = [
        (Keycode::Tab, "Tab"),
        (Keycode::F2, "F2"),
        (Keycode::F3, "F3"),
        (Keycode::F4, "F4"),
        (Keycode::F5, "F5"),
        (Keycode::F6, "F6"),
        (Keycode::F7, "F7"),
        (Keycode::F9, "F9"),
        (Keycode::F10, "F10"),
        (Keycode::F11, "F11"),
        (Keycode::F12, "F12"),
        (Keycode::P, "P"),
        (Keycode::L, "L"),
        (Keycode::O, "O"),
        (Keycode::U, "U"),
    ];
    KEYS.into_iter()
        .find(|(_, label)| bindings.check_conflict("", label).is_none())
        .unwrap_or((Keycode::Tab, "Tab"))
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
