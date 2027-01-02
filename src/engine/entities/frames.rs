//! Publish only dirty entity poses, fades, attached lights and animated leaves.

use super::id::{EntityHandle, EntityId};
use super::{EntityWorld, WorldTick, balloon, components};
use crate::engine::scene::{EntityFrame, GlowCue, PoseCue};

impl EntityWorld {
    pub(super) fn publish_tick_frames(&mut self, tick: &mut WorldTick) {
        tick.frames_dirty |= !tick.frames_dirty && self.creature_frames_changed();
        if tick.frames_dirty {
            self.rebuild_entity_frames();
        } else {
            self.refresh_balloon_frames();
        }
    }

    /// The fade opacity of one entity at the current simulation time; `1.0`
    /// when it has no `fade` component.
    pub(super) fn frame_opacity(&self, handle: EntityHandle) -> f32 {
        if self
            .components
            .light_responses
            .get(handle)
            .is_some_and(components::LightResponse::hidden)
        {
            return 0.0;
        }
        self.components
            .fades
            .get(handle)
            .map_or(1.0, |fade| fade.opacity_at(self.sim_time))
    }

    /// The attached-light cue of one entity, when it carries a `glow`.
    fn frame_glow(&self, handle: EntityHandle) -> Option<GlowCue> {
        self.components
            .glows
            .get(handle)
            .filter(|glow| glow.enabled)
            .map(|glow| GlowCue {
                socket: glow.socket.clone(),
                offset: glow.offset,
                color: glow.color,
                intensity: glow.intensity,
                range: glow.range,
                fade_with_opacity: glow.fade_with_opacity,
            })
    }

    fn frame_shadow_only(&self, instance_id: &str) -> bool {
        self.handle_of(instance_id)
            .and_then(|handle| self.components.renderables.get(handle))
            .is_some_and(|renderable| renderable.shadow_only)
    }

    fn frame_balloon(&self, handle: EntityHandle) -> Option<balloon::BalloonPose> {
        self.components
            .balloons
            .get(handle)
            .map(|def| balloon::sample(def, self.sim_time))
    }

    /// Refreshes retained balloon cues without rebuilding frame ids or vectors.
    fn refresh_balloon_frames(&mut self) {
        for (handle, def) in self.components.balloons.iter() {
            let Some(id) = self.names.id_of(handle).map(EntityId::as_str) else {
                continue;
            };
            if let Some(frame) = self
                .entity_frames
                .iter_mut()
                .find(|frame| frame.instance_id == id)
            {
                frame.balloon = Some(balloon::sample(def, self.sim_time));
            }
        }
    }

    /// The fade opacity and attached-light cue of one placed instance, at the
    /// current simulation time.
    fn frame_visuals(&self, instance_id: &str) -> (f32, Option<GlowCue>) {
        self.handle_of(instance_id).map_or((1.0, None), |handle| {
            (self.frame_opacity(handle), self.frame_glow(handle))
        })
    }

    /// Whether fade control is active even when no authored route is running.
    pub(super) fn any_enabled_fade(&self) -> bool {
        self.components.fades.iter().any(|(_, fade)| fade.enabled)
    }

    /// Compare the controller-owned frame in place before allocating a new
    /// articulated cue. Explicit lifecycle and action rebuilds remain eager.
    fn creature_frames_changed(&self) -> bool {
        let retained = |id: &str| {
            self.entity_frames
                .iter()
                .rev()
                .find(|frame| frame.instance_id == id)
        };
        self.guests.iter().any(|guest| {
            !self.physics_actors.contains_key(&guest.state.id)
                && retained(&guest.state.id).is_none_or(|frame| {
                    !guest.matches_frame_pose(frame)
                        || self.creature_visuals_changed(frame, guest.enabled(), true)
                })
        }) || self.feltlings.iter().any(|feltling| {
            !self.physics_actors.contains_key(&feltling.state.id)
                && retained(&feltling.state.id).is_none_or(|frame| {
                    !feltling.matches_frame_pose(frame)
                        || self.creature_visuals_changed(frame, feltling.enabled(), false)
                })
        })
    }

    fn creature_visuals_changed(&self, frame: &EntityFrame, enabled: bool, guest: bool) -> bool {
        let owner = self.handle_of(&frame.instance_id);
        let opacity = if enabled {
            owner.map_or(1.0, |handle| self.frame_opacity(handle))
        } else {
            0.0
        };
        let has_glow = enabled
            && owner
                .and_then(|handle| self.components.glows.get(handle))
                .is_some_and(|glow| glow.enabled);
        let shadow_only = enabled && guest && self.frame_shadow_only(&frame.instance_id);
        frame.opacity.to_bits() != opacity.to_bits()
            || frame.glow.is_some() != has_glow
            || frame.shadow_only != shadow_only
    }

    fn append_creature_frames(&mut self) {
        for guest in &self.guests {
            self.entity_frames
                .retain(|frame| frame.instance_id != guest.state.id);
            let (opacity, glow) = self.frame_visuals(&guest.state.id);
            let mut frame = if self.physics_actors.contains_key(&guest.state.id) {
                Self::ragdoll_visual_frame(&guest.state.id, guest.enabled())
            } else {
                guest.frame()
            };
            frame.opacity *= opacity;
            frame.glow = if guest.enabled() { glow } else { None };
            frame.shadow_only = guest.enabled() && self.frame_shadow_only(&guest.state.id);
            self.entity_frames.push(frame);
        }
        for feltling in &self.feltlings {
            self.entity_frames
                .retain(|frame| frame.instance_id != feltling.state.id);
            let (opacity, glow) = self.frame_visuals(&feltling.state.id);
            let mut frame = if self.physics_actors.contains_key(&feltling.state.id) {
                Self::ragdoll_visual_frame(&feltling.state.id, feltling.enabled())
            } else {
                feltling.frame()
            };
            frame.opacity *= opacity;
            frame.glow = if feltling.enabled() { glow } else { None };
            self.entity_frames.push(frame);
        }
        self.retired_feltling_frames
            .retain(|frame| self.names.get(&frame.instance_id).is_none());
        self.entity_frames
            .extend(self.retired_feltling_frames.iter().cloned());
        self.retired_guest_frames
            .retain(|frame| self.names.get(&frame.instance_id).is_none());
        self.entity_frames
            .extend(self.retired_guest_frames.iter().cloned());
    }

    /// Rebuilds the character handoff in playback order. Route and AI frames
    /// carry live transforms; a non-routed animation override is cue-only.
    /// Fade, glow and other visuals can also own a frame without locomotion.
    pub fn rebuild_entity_frames(&mut self) {
        self.entity_frame_time = Some(self.sim_time);
        self.entity_frames.clear();
        // AI agents own their locomotion: their frame carries the live
        // transform and the state-driven pose, and wins over a route with the
        // same id (validation rejects authoring both).
        for agent in self.ai.agents() {
            // A scripted performance (a sequence's `play_animation`) owns the
            // pose while the agent is frozen in a catch or scripted state;
            // once ordinary locomotion resumes, the state-driven gait wins so
            // a finished one-shot cannot pin the agent in a held pose.
            let carrying_cue = self.ai_frame_cue(agent);
            let head_target = self
                .ai
                .conversation_gaze(agent.handle)
                .filter(|_| agent.has_held_seat());
            let (opacity, glow) = self.frame_visuals(&agent.instance_id);
            self.entity_frames.push(EntityFrame {
                head_target,
                rigid_transform: None,
                instance_id: agent.instance_id.clone(),
                // The frame contract is radians with 0 facing world +Z, the
                // same unit as `RouteState::yaw` and `Character::set_pose`.
                // The AI stores degrees, so this handoff is the one place
                // that converts; nothing downstream may re-interpret the
                // value as degrees.
                transform: Some((
                    self.horde_render_position(agent.handle, agent.position),
                    agent.yaw_degrees.to_radians(),
                )),
                cue: Some(carrying_cue),
                opacity: opacity * agent.opacity(),
                glow,
                shadow_only: self.frame_shadow_only(&agent.instance_id),
                balloon: self
                    .handle_of(&agent.instance_id)
                    .and_then(|handle| self.frame_balloon(handle)),
            });
        }
        for (index, route) in self.routes.routes().iter().enumerate() {
            if self.ai.agent(&route.instance_id).is_some()
                || self.physics_actors.contains_key(&route.instance_id)
            {
                continue;
            }
            let Some(state) = self.route_states.get(index) else {
                continue;
            };
            let cue = self
                .animation_override(&route.instance_id)
                .cloned()
                .unwrap_or_else(|| {
                    if state.paused {
                        PoseCue::Idle
                    } else {
                        state.cue.clone()
                    }
                });
            let (opacity, glow) = self.frame_visuals(&route.instance_id);
            self.entity_frames.push(EntityFrame {
                head_target: None,
                rigid_transform: None,
                instance_id: route.instance_id.clone(),
                transform: Some((state.position, state.yaw)),
                cue: Some(cue),
                opacity,
                glow,
                shadow_only: self.frame_shadow_only(&route.instance_id),
                balloon: None,
            });
        }
        for (instance_id, cue) in &self.animation_overrides {
            if self
                .routes
                .routes()
                .iter()
                .any(|route| route.instance_id == *instance_id)
                || self.ai.agent(instance_id).is_some()
            {
                continue;
            }
            let (opacity, glow) = self.frame_visuals(instance_id);
            // The renderer matches frames to the characters it claimed; a
            // frame for an instance it does not draw is ignored there.
            self.entity_frames.push(EntityFrame {
                head_target: None,
                rigid_transform: None,
                instance_id: instance_id.clone(),
                transform: None,
                cue: Some(cue.clone()),
                opacity,
                glow,
                shadow_only: self.frame_shadow_only(instance_id),
                balloon: self
                    .handle_of(instance_id)
                    .and_then(|handle| self.frame_balloon(handle)),
            });
        }
        self.append_visual_frames();
        self.append_animated_door_frames();
        self.append_creature_frames();
        self.append_escalator_frames();
    }

    fn append_animated_door_frames(&mut self) {
        for door in &self.fixed_mechanisms.animated_doors {
            self.entity_frames
                .retain(|frame| frame.instance_id != door.id);
            self.entity_frames.push(EntityFrame {
                head_target: None,
                rigid_transform: None,
                instance_id: door.id.clone(),
                transform: None,
                cue: Some(door.cue()),
                opacity: 1.0,
                shadow_only: false,
                glow: None,
                balloon: None,
            });
        }
    }

    fn append_visual_frames(&mut self) {
        // A placed entity that carries a fade or a glow but no route, AI or
        // animation override still needs a frame: its opacity and its attached
        // light change every tick even though nothing moves. Without this a
        // fade-only character would never fade.
        let mut visual_handles: Vec<EntityHandle> = self
            .components
            .fades
            .iter()
            .map(|(handle, _)| handle)
            .collect();
        for (handle, _) in self.components.glows.iter() {
            if !visual_handles.contains(&handle) {
                visual_handles.push(handle);
            }
        }
        for (handle, _) in self.components.balloons.iter() {
            if !visual_handles.contains(&handle) {
                visual_handles.push(handle);
            }
        }
        for (handle, renderable) in self.components.renderables.iter() {
            if renderable.shadow_only && !visual_handles.contains(&handle) {
                visual_handles.push(handle);
            }
        }
        for handle in visual_handles {
            let Some(instance_id) = self.id_of(handle).map(str::to_string) else {
                continue;
            };
            if self
                .entity_frames
                .iter()
                .any(|frame| frame.instance_id == instance_id)
            {
                continue;
            }
            let opacity = self.frame_opacity(handle);
            let glow = self.frame_glow(handle);
            self.entity_frames.push(EntityFrame {
                head_target: None,
                rigid_transform: None,
                shadow_only: self.frame_shadow_only(&instance_id),
                instance_id,
                transform: None,
                // Visibility alone must not seize animation ownership. Keep
                // the historical idle cue for existing visual components.
                cue: (self.components.fades.contains(handle)
                    || self.components.glows.contains(handle)
                    || self.components.balloons.contains(handle))
                .then_some(PoseCue::Idle),
                opacity,
                glow,
                balloon: self.frame_balloon(handle),
            });
        }
    }
}
