//! Session-only presentation of the remote mannequin and recent chat.

use super::play::{ChatText, Peer, PeerPose};
use crate::engine::collision::{PLAYER_HEIGHT, ray_aabb_entry};
use crate::engine::interact::clear_line_of_sight_indexed;
use crate::engine::package::world::PackageRevision;
use crate::engine::physics::ItemWorld;
use crate::engine::render::{DrawableSize, RenderCamera, Renderer, Vertex};
use crate::game::player_colour::PlayerColour;
use crate::game::player_model::MannequinFit;
use crate::game::{Game, ui, world_labels};
use glam::{Quat, Vec3};
use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

const MODEL: &str = "@multiplayer-peer";
const CHAT_LINES: usize = 5;
const CHAT_VISIBLE: Duration = Duration::from_secs(12);
const CHAT_COOLDOWN: Duration = Duration::from_millis(350);
const STALE_POSE: Duration = Duration::from_millis(750);

#[derive(Default)]
pub(in crate::game) struct Presence {
    pub(in crate::game) peer: Option<Peer>,
    pub(in crate::game) draft: Option<String>,
    pub(in crate::game) travel: Option<u64>,
    pub(in crate::game) regroup: RegroupRequest,
    last_message: Option<Instant>,
    messages: VecDeque<ChatLine>,
    avatar: Option<Avatar>,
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
    when: Instant,
}

struct Avatar {
    fit: MannequinFit,
    feet: Vec3,
    yaw: f32,
}

impl Presence {
    pub(in crate::game) fn matches_world(&self, path: &Path, revision: &PackageRevision) -> bool {
        self.peer.as_ref().is_some_and(|peer| {
            peer.source.entry.path == path && peer.source.revision.same_archive(revision)
        })
    }

    pub(in crate::game) fn clear(&mut self, renderer: &mut Renderer) {
        self.remove_avatar(renderer);
        *self = Self::default();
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
        self.push_chat(format!("You: {text}"));
    }

    pub(in crate::game) fn chat_received(&mut self, text: &ChatText) {
        if let Some(peer) = &self.peer {
            self.push_chat(format!("{}: {}", peer.name.as_str(), text.as_str()));
        }
    }

    fn push_chat(&mut self, text: String) {
        if self.messages.len() >= CHAT_LINES {
            drop(self.messages.pop_front());
        }
        self.messages.push_back(ChatLine {
            text,
            when: Instant::now(),
        });
    }

    pub(in crate::game) fn draw_chat(&self, vertices: &mut Vec<Vertex>) {
        let visible = self
            .messages
            .iter()
            .filter(|message| self.draft.is_some() || message.when.elapsed() < CHAT_VISIBLE);
        let mut y = 156.0;
        for message in visible {
            chat_line(vertices, &message.text, y, [0.94, 0.95, 1.0]);
            y += 12.0;
        }
        if let Some(text) = &self.draft {
            chat_line(vertices, &format!("Say: {text}_"), 220.0, [1.0; 3]);
        } else if self.peer.is_some() {
            ui::draw_text(vertices, "T  Chat", 16.0, 220.0, 0.75, [0.78, 0.82, 0.85]);
        }
    }

    pub(in crate::game) fn sync_avatar(
        &mut self,
        renderer: &mut Renderer,
        pose: Option<PeerPose>,
        delta: f32,
    ) {
        self.name_visible = false;
        let Some((peer, current)) = self
            .peer
            .as_ref()
            .zip(pose)
            .filter(|(_, current)| current.received.elapsed() < STALE_POSE)
        else {
            self.remove_avatar(renderer);
            return;
        };
        let colour = peer.remote_colour;
        if self
            .avatar
            .as_mut()
            .is_some_and(|avatar| avatar.update(renderer, &current, delta))
        {
            return;
        }
        self.avatar = None;
        if !self.spawn_failed {
            match Avatar::spawn(renderer, &current, colour) {
                Ok(avatar) => self.avatar = Some(avatar),
                Err(error) => {
                    self.spawn_failed = true;
                    crate::engine::logging::warn_once("multiplayer-avatar", error);
                }
            }
        }
    }

    fn remove_avatar(&mut self, renderer: &mut Renderer) {
        if self.avatar.take().is_some() {
            let _removed = renderer.despawn_runtime_character(MODEL);
        }
        self.spawn_failed = false;
        self.name_visible = false;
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
            .character_socket_transform(MODEL, "head")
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
            world_labels::draw_world_label(vertices, peer.name.as_str(), x, y);
            self.name_visible = true;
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
        })
    }
}

impl Avatar {
    fn spawn(
        renderer: &mut Renderer,
        current: &PeerPose,
        colour: PlayerColour,
    ) -> Result<Self, String> {
        let feet = current.pose.feet();
        let yaw = current.pose.yaw();
        let fit = MannequinFit::spawn(renderer, MODEL, feet, yaw)?;
        if !renderer.set_runtime_character_tint(MODEL, colour.linear_rgb()) {
            let _removed = renderer.despawn_runtime_character(MODEL);
            return Err("The multiplayer mannequin colour could not be applied".into());
        }
        Ok(Self { fit, feet, yaw })
    }

    fn update(&mut self, renderer: &mut Renderer, current: &PeerPose, delta: f32) -> bool {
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
        let _posed = renderer.set_runtime_character_locomotion(MODEL, current.pose.locomotion());
        let _clock = renderer.set_runtime_character_frame_delta(MODEL, delta);
        renderer.set_runtime_character_pose(MODEL, position.to_array(), rotation.to_array())
    }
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

fn chat_line(vertices: &mut Vec<Vertex>, text: &str, y: f32, colour: [f32; 3]) {
    let scale = (406.0 / ui::text_width(text, 1.0).max(1.0)).min(0.85);
    let right = ui::text_width(text, scale) + 21.0;
    ui::add_rect_rgba(
        vertices,
        12.0,
        y - 1.0,
        right,
        y + 9.0,
        [0.03, 0.04, 0.05, 0.74],
    );
    ui::draw_text(vertices, text, 16.0, y, scale, colour);
}
