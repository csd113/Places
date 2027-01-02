//! UI for a borrowed view of nearby players and recent chat.
use crate::engine::{
    collision::{PLAYER_HEIGHT, ray_aabb_entry},
    interact::clear_line_of_sight_indexed,
    physics::ItemWorld,
    render::{DrawableSize, RenderCamera, Renderer, Vertex},
};
use crate::game::{
    Game,
    multiplayer::{CHAT_WIDTH, PeerVisit, PresenceView, Role, map_display_name},
    ui::{self, world_labels},
};
use glam::Vec3;
use std::time::Duration;

const CHAT_VISIBLE: Duration = Duration::from_secs(9);
const CHAT_STEP: f32 = 8.0;
const CHAT_SCALE: f32 = 0.7;

impl PresenceView<'_> {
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

    pub(in crate::game) fn draw_roster<'a>(
        &self,
        vertices: &mut Vec<Vertex>,
        local_name: &str,
        map: (&str, &str),
        role: Role,
        squad: Option<impl Iterator<Item = &'a str> + Clone>,
        visit: Option<&PeerVisit>,
    ) {
        const LEFT: f32 = 230.0;
        const RIGHT: f32 = 468.0;
        const TEXT: [f32; 3] = [1.0, 0.95, 0.84];
        const MUTED: [f32; 3] = [0.72, 0.71, 0.65];
        let (title, member) = map;
        let capacity = if squad.is_some() { 4_u8 } else { 2_u8 };
        let mut companions = squad.into_iter().flatten();
        let count = 1_usize
            .saturating_add(usize::from(self.peer.is_some()))
            .saturating_add(companions.clone().count());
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
            &map_display_name(title),
            48.0,
            TEXT,
            MUTED,
        );
        if let Some((name, peer_map)) = self.peer {
            let peer_title = visit.map_or(peer_map, PeerVisit::title);
            let label = if role == Role::Guest { "Host" } else { "" };
            roster_row(vertices, name, label, peer_title, 70.0, TEXT, MUTED);
        }
        for (name, y) in companions.by_ref().zip([92.0, 114.0]) {
            roster_row(vertices, name, "", title, y, TEXT, MUTED);
        }
    }

    pub(in crate::game) fn draw_name(
        &self,
        vertices: &mut Vec<Vertex>,
        camera: RenderCamera,
        drawable: DrawableSize,
        game: &Game,
        renderer: &Renderer,
        items: &ItemWorld,
    ) -> bool {
        let Some(((name, _), feet)) = self.peer.zip(self.avatar_feet) else {
            return false;
        };
        let Some(head) = renderer
            .character_socket_transform(self.model, "head")
            .map(|socket| socket.w_axis.truncate())
        else {
            return false;
        };
        let Some((direction, distance)) = aimed_at_avatar(camera, feet, head.y) else {
            return false;
        };
        if items
            .first_body_hit(camera.position, direction, distance)
            .is_some()
        {
            return false;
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
                world_labels::draw_world_label(vertices, name, x, top);
                return true;
            }
        }
        false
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
