//! Real actor loose-prop ownership in the private Quick Test world.
use std::collections::BTreeMap;

use glam::{EulerRot, Mat4, Quat, Vec3};

use crate::engine::{
    ai::{authoring::UsePoint, controller::OperationToken},
    level::CarryDef,
    physics::{ItemPose, ItemWorld},
    render::Renderer,
};
use crate::game::{
    Game,
    app::carry_runtime::{ContactMotion, GripAlignment, OwnedItemReset},
};

struct Pickup {
    token: OperationToken,
    item: String,
    def: CarryDef,
    motion: ContactMotion,
}

struct Held {
    token: OperationToken,
    key: u64,
    item: String,
    def: CarryDef,
    local: Mat4,
    alignment: Option<GripAlignment>,
    putdown: Option<ContactMotion>,
}

#[derive(Default)]
pub(super) struct Carry {
    sources: BTreeMap<String, (u64, OwnedItemReset)>,
    pickups: BTreeMap<String, Pickup>,
    held: BTreeMap<String, Held>,
    use_contacts: BTreeMap<OperationToken, UsePoint>,
}

fn grip(def: &CarryDef) -> Mat4 {
    let [x, y, z] = def.rotation_degrees.map(f32::to_radians);
    Mat4::from_rotation_translation(
        Quat::from_euler(EulerRot::XYZ, x, y, z),
        Vec3::from_array(def.offset),
    )
}

fn point(renderer: &Renderer, actor: &str, def: &CarryDef) -> Option<Vec3> {
    Some(
        renderer
            .character_socket_transform(actor, &def.socket)?
            .mul_mat4(&grip(def))
            .transform_point3(Vec3::ZERO),
    )
}

fn contact_clip(game: &Game, actor: &str, prefix: &str) -> bool {
    game.entity_frames()
        .iter()
        .find(|frame| frame.instance_id == actor)
        .and_then(|frame| frame.cue.as_ref())
        .and_then(crate::engine::entity::PoseCue::clip_name)
        .is_some_and(|name| name.starts_with(prefix))
}

impl Carry {
    pub(super) fn register(&mut self, item: String, key: u64, reset: OwnedItemReset) {
        drop(self.sources.insert(item, (key, reset)));
    }

    pub(super) fn request_pickup(
        &mut self,
        game: &Game,
        renderer: &Renderer,
        token: OperationToken,
        item: String,
    ) -> Result<(), String> {
        let Some(actor) = game.entities().id_of(token.owner) else {
            return Ok(());
        };
        if self.held.contains_key(actor) || !game.entities().ai_pickup_valid(token, &item) {
            return Ok(());
        }
        let Some(carry) = game.entities().components().carries.get(token.owner) else {
            return Ok(());
        };
        let def = &carry.def;
        if !self.sources.contains_key(&item) {
            return Err(
                "Quick Test pickup requires an exact authored carry item with a movable body."
                    .into(),
            );
        }
        if !contact_clip(game, actor, "pick_up_")
            || !renderer.character_has_clip(actor, &def.idle_clip)
            || !renderer.character_has_clip(actor, &def.walk_clip)
        {
            return Err(
                "Quick Test pickup requires a contact clip and both carry clips on the actor rig."
                    .into(),
            );
        }
        let Some(pos) = point(renderer, actor, def) else {
            return Err("Quick Test pickup could not resolve its posed hand socket.".into());
        };
        let _previous = self.pickups.insert(
            actor.into(),
            Pickup {
                token,
                item,
                def: def.clone(),
                motion: ContactMotion::new(pos),
            },
        );
        Ok(())
    }

    pub(super) fn request_putdown(
        &mut self,
        game: &Game,
        renderer: &Renderer,
        token: OperationToken,
        contact: Vec3,
    ) -> Result<(), String> {
        let Some(actor) = game.entities().id_of(token.owner) else {
            return Ok(());
        };
        let Some(held) = self.held.get_mut(actor).filter(|held| held.token == token) else {
            return Ok(());
        };
        if !contact_clip(game, actor, "set_down_") {
            return Err("Quick Test set-down requires a posed contact clip.".into());
        }
        if let Some(pos) = point(renderer, actor, &held.def) {
            let mut motion = ContactMotion::new(pos);
            motion.expect_placement(
                contact,
                game.entities().ai_feltling_tabletop(token, contact.y),
            );
            held.putdown = Some(motion);
        }
        Ok(())
    }

    pub(super) fn request_use_contact(&mut self, token: OperationToken, point: UsePoint) {
        if self.use_contacts.len() < 64 {
            let _previous = self.use_contacts.insert(token, point);
        }
    }

    pub(super) fn update(
        &mut self,
        game: &mut Game,
        world: &mut ItemWorld,
        renderer: &mut Renderer,
        dt: f32,
    ) {
        // Chair and reserved-item shelf contacts use the player's same
        // posed socket tolerance and shared world acknowledgment. The shelf
        // also waits for the original item to be physical and near the support.
        self.use_contacts.retain(|token, point| {
            let ai = game.entities().ai();
            if !ai.native_contact_valid(*token) {
                return false;
            }
            let socket_near = point.socket.as_deref().is_none_or(|socket| {
                game.entities()
                    .id_of(token.owner)
                    .and_then(|actor| renderer.character_socket_transform(actor, socket))
                    .is_some_and(|pose| {
                        pose.transform_point3(Vec3::ZERO)
                            .distance(Vec3::from_array(point.contact))
                            <= 0.18
                    })
            });
            !(socket_near && game.entities_mut().confirm_ai_contact(*token, point))
        });
        if self.pickups.is_empty() && self.held.is_empty() {
            return;
        }
        self.update_pickups(game, world, renderer, dt);
        let mut released = Vec::new();
        for (actor, held) in &mut self.held {
            let Some(socket) = renderer.character_socket_transform(actor, &held.def.socket) else {
                continue;
            };
            if let Some(alignment) = &mut held.alignment {
                held.local = alignment.advance(dt);
                if held.local == alignment.target {
                    held.alignment = None;
                }
            }
            let (_, rotation, position) =
                socket.mul_mat4(&held.local).to_scale_rotation_translation();
            let _moved =
                renderer.set_runtime_model_pose(held.key, position.to_array(), rotation.to_array());
            game.entities_mut()
                .observe_carried_pose(&held.item, position);
            let live = game.entities().ai().operation_valid(held.token);
            let placing = game.entities().ai().operation_running(held.token)
                && contact_clip(game, actor, "set_down_")
                && held.putdown.as_mut().is_some_and(|motion| {
                    let pos = socket
                        .mul_mat4(&grip(&held.def))
                        .transform_point3(Vec3::ZERO);
                    motion.at_contact(pos, dt)
                });
            if (!live || placing)
                && let Some((_, reset)) = self.sources.get(&held.item)
                && reset
                    .restore(world, held.key, Some(ItemPose { position, rotation }))
                    .is_ok()
            {
                released.push(actor.clone());
                crate::engine::logging::info(format_args!(
                    "[quick-test carry] physical release: {actor} {} {} {:?} contact={placing}",
                    held.item, held.key, position,
                ));
            }
        }
        for actor in released {
            if let Some(held) = self.held.remove(&actor)
                && let Some(center) = world.body_center(held.key)
            {
                game.entities_mut().observe_carried_pose(&held.item, center);
            }
            game.entities_mut().confirm_item_release(&actor);
        }
    }

    fn update_pickups(
        &mut self,
        game: &mut Game,
        world: &mut ItemWorld,
        renderer: &Renderer,
        dt: f32,
    ) {
        self.pickups.retain(|actor, req| {
            game.entities().ai().operation_valid(req.token) && contact_clip(game, actor, "pick_up_")
        });
        let ready: Vec<_> = self
            .pickups
            .iter_mut()
            .filter_map(|(actor, req)| {
                if !game.entities().ai_pickup_valid(req.token, &req.item) {
                    return None;
                }
                let (key, _) = self.sources.get(&req.item)?;
                if world.held() == Some(*key) {
                    return None;
                }
                let pos = point(renderer, actor, &req.def)?;
                if !req.motion.at_contact(pos, dt) {
                    return None;
                }
                let bounds = renderer.runtime_model_world_bounds(*key)?;
                let near = pos.clamp(Vec3::from_array(bounds.min), Vec3::from_array(bounds.max));
                (near.distance(pos) <= 0.16).then(|| actor.clone())
            })
            .collect();
        for actor in ready {
            let Some(req) = self.pickups.remove(&actor) else {
                continue;
            };
            let Some(&(key, _)) = self.sources.get(&req.item) else {
                continue;
            };
            let mut original = None;
            world.for_each_pose(|body, pose| {
                if body == key {
                    original = Some(pose);
                }
            });
            let Some(pose) = original else {
                continue;
            };
            let Some(socket) = renderer.character_socket_transform(&actor, &req.def.socket) else {
                continue;
            };
            let local = socket.inverse().mul_mat4(&Mat4::from_rotation_translation(
                pose.rotation,
                pose.position,
            ));
            if world.held() == Some(key) || !world.remove_movable(key) {
                continue;
            }
            game.entities_mut().confirm_handoff(&actor, &req.item);
            crate::engine::logging::info(format_args!(
                "[quick-test carry] physical pickup: {actor} {} {key} {:?}",
                req.item, pose.position,
            ));
            let alignment = Some(GripAlignment::new(local, grip(&req.def)));
            drop(self.held.insert(
                actor,
                Held {
                    token: req.token,
                    key,
                    item: req.item,
                    def: req.def,
                    local,
                    alignment,
                    putdown: None,
                },
            ));
        }
    }
}
