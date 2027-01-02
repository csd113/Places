//! Thin frame-loop hooks for joined LAN play and linked travel.

use super::super::{AppState, Event, FrameLoop, Keycode, LoadIntent, loading};
use crate::engine::render::{DrawableSize, RenderCamera};
use crate::game::input::{Control, pressed_key};
use crate::game::multiplayer::{ChatText, Command, Pose, RegroupRequest, Session, WaveSource};
use crate::game::settings::CHAT_KEY;
use sdl3::keyboard::Mod;

impl FrameLoop<'_> {
    pub(in crate::game::app) fn request_player_wave(&mut self) {
        if self.input_handler.state().was_pressed(Control::Wave) && self.player_wave_available() {
            self.console_runtime.player_model.request_wave(self.game);
        }
    }

    fn player_wave_available(&self) -> bool {
        self.window_focused
            && self.multiplayer.presence.draft.is_none()
            && self.local_play_overlay_available()
    }

    pub(in crate::game::app) fn retire_player_wave(&mut self) {
        self.input_handler.state_mut().clear_press(Control::Wave);
        self.console_runtime.player_model.cancel_wave(self.renderer);
    }

    pub(in crate::game::app) fn sync_player_mannequin(&mut self, delta: f32) {
        if self.prop_hunt_active() {
            return;
        }
        let wave_available = self.player_wave_available();
        let model = &mut self.console_runtime.player_model;
        let wave_requested = model.take_wave_request(self.game);
        if !wave_available {
            model.cancel_wave(self.renderer);
        }
        let colour = self
            .multiplayer
            .presence
            .local_colour(self.settings.player_colour);
        if let Err(problem) = model.sync(
            self.game,
            colour,
            delta,
            self.renderer,
            &mut self.items.world,
        ) {
            crate::engine::logging::warn_once("player-model", format!("Player model: {problem}"));
        } else if wave_available
            && wave_requested
            && model.start_wave(self.renderer)
            && let Some(loaded) = self.current_level.as_ref()
        {
            let links = self
                .multiplayer
                .others
                .iter()
                .filter_map(|link| link.session.as_ref());
            for session in self.multiplayer.session.iter().chain(links) {
                session.share_wave(&loaded.entry.id, self.game.reset_count());
            }
        }
    }

    pub(in crate::game::app) fn sync_local_avatar(&mut self, delta: f32) {
        if self.prop_hunt_active() {
            self.sync_hunt_avatars(delta);
            return;
        }
        // Sample and advance once, even when hosting multiple visitors.
        let tool = self.game.equipped_tool();
        let hands = self.sync_player_hands(tool, delta);
        let local_pose = Pose::from_game(self.game, tool, self.flashlight_is_lit(), hands);
        self.for_each_link(|app| app.sync_link_avatar(delta, local_pose));
        let waves_active = self.local_play_overlay_available();
        let companions = self
            .multiplayer
            .horde_scene
            .as_ref()
            .map(|scene| (&scene.teammates, scene.received))
            .or_else(|| {
                let scene = self.multiplayer.remote_scene.as_ref()?;
                Some((scene.companions.as_ref()?, scene.received))
            });
        if let Some((visitors, received)) = companions
            && let Some(host) = self.multiplayer.presence.peer.as_ref()
        {
            visitors.sync_guests(
                (host, received),
                &mut self.multiplayer.others,
                self.renderer,
                self.game,
                waves_active,
                delta,
            );
        }
    }
    fn sync_link_avatar(&mut self, delta: f32, local_pose: Pose) {
        let waves_active =
            self.multiplayer.presence.peer.is_some() && self.local_play_overlay_available();
        if let Some(session) = &self.multiplayer.session {
            // A downed or paused host still relays gestures between living
            // guests. Its own view observes the ordinary cancellation rules.
            session.set_wave_receiving(waves_active || self.hosted_horde_clock_active());
        }
        let reset = self.game.reset_count();
        let (pose, wave) = if self.load_intent.is_none()
            && self.multiplayer.presence.peer.is_some()
            && let (Some(session), Some(loaded), Some(revision)) = (
                &self.multiplayer.session,
                self.current_level.as_ref(),
                self.checkpoints.live_revision.as_ref(),
            )
            && !session.stopping()
        {
            if !self
                .multiplayer
                .presence
                .matches_world(&loaded.entry.path, revision)
            {
                self.local_gameplay_error(
                    "Local multiplayer ended because the shared package changed.".into(),
                );
                return;
            }
            let member = &loaded.entry.id;
            session.share_pose(member, local_pose, reset);
            let wave = session.take_peer_wave(member, reset);
            (session.peer_pose(member), wave)
        } else {
            (None, None)
        };
        self.multiplayer.presence.sync_avatar(
            self.renderer,
            pose,
            WaveSource::Direct(wave),
            self.game,
            waves_active,
            delta,
        );
    }

    pub(in crate::game::app) fn draw_local_play(
        &mut self,
        camera: RenderCamera,
        drawable: DrawableSize,
    ) {
        if self.prop_hunt_active() {
            return;
        }
        self.draw_local_roster();
        let presence = &mut self.multiplayer.presence;
        presence.view().draw_chat(self.ui_scratch);
        if presence.draft.is_none() && !self.game.cinematic_owns_controls() {
            for visitor in std::iter::once(presence).chain(
                self.multiplayer
                    .others
                    .iter_mut()
                    .map(|link| &mut link.presence),
            ) {
                if visitor.view().draw_name(
                    self.ui_scratch,
                    camera,
                    drawable,
                    self.game,
                    self.renderer,
                    &self.items.world,
                ) {
                    visitor.mark_name_visible();
                }
            }
        }
    }

    fn draw_local_roster(&mut self) {
        if self.multiplayer.presence.roster.is_none() || !self.local_roster_available() {
            return;
        }
        if let Some(loaded) = &self.current_level {
            let session = self.multiplayer.session.as_ref();
            let role = session.map_or(crate::game::multiplayer::Role::Host, Session::role);
            let visit = session.and_then(Session::peer_visit);
            self.multiplayer.presence.view().draw_roster(
                self.ui_scratch,
                self.settings.multiplayer_name.as_str(),
                (loaded.display_name(), &loaded.level.id),
                role,
                (self.game.entities().has_horde()
                    || self.multiplayer.group_host
                    || self
                        .multiplayer
                        .remote_scene
                        .as_ref()
                        .is_some_and(|scene| scene.companions.is_some()))
                .then(|| {
                    self.multiplayer.others.iter().filter_map(|link| {
                        link.presence.peer.as_ref().map(|peer| peer.name.as_str())
                    })
                }),
                visit.as_ref(),
            );
        }
    }

    pub(in crate::game::app) fn local_roster_key(&mut self, event: &Event) -> bool {
        let Event::KeyDown {
            keycode: Some(key),
            repeat: false,
            keymod,
            timestamp: _,
            window_id: _,
            scancode: _,
            which: _,
            raw: _,
        } = event
        else {
            return false;
        };
        if keymod.intersects(
            Mod::LSHIFTMOD
                | Mod::RSHIFTMOD
                | Mod::LALTMOD
                | Mod::RALTMOD
                | Mod::LCTRLMOD
                | Mod::RCTRLMOD
                | Mod::LGUIMOD
                | Mod::RGUIMOD,
        ) || !self.local_roster_available()
            || *key != crate::game::settings::roster_key(&self.settings.bindings).0
        {
            return false;
        }
        self.multiplayer.presence.roster = Some(*key);
        true
    }

    pub(in crate::game::app) fn release_local_roster(&mut self, event: &Event) -> bool {
        if let Event::KeyUp {
            keycode: Some(key),
            timestamp: _,
            window_id: _,
            scancode: _,
            keymod: _,
            repeat: _,
            which: _,
            raw: _,
        } = event
            && self.multiplayer.presence.roster == Some(*key)
        {
            self.multiplayer.presence.roster = None;
            return true;
        }
        false
    }

    fn local_roster_available(&self) -> bool {
        self.window_focused
            && (self.multiplayer.host.is_some() || self.multiplayer.presence.peer.is_some())
            && self.multiplayer.presence.draft.is_none()
            && self.local_play_overlay_available()
    }

    fn local_play_overlay_available(&self) -> bool {
        !self.prop_hunt_active()
            && self.game.app_state() == AppState::Playing
            && self.load_intent.is_none()
            && !self.console.is_open()
            && !self.gameplay_controls_blocked()
            && self.message.is_none()
            && self.outcome.is_none()
            && !self.ui_state.status_is_modal()
    }

    pub(in crate::game::app) fn handle_local_chat(&mut self, event: &Event) -> bool {
        if let Some(draft) = &mut self.multiplayer.presence.draft {
            if let Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } = event
            {
                ChatText::append(draft, text);
            }
            if let Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                repeat: _,
                which: _,
                raw: _,
            } = event
            {
                let _removed = draft.pop();
            }
            if pressed_key(event) == Some(Keycode::Escape) {
                self.close_local_chat();
            } else if matches!(pressed_key(event), Some(Keycode::Return | Keycode::KpEnter)) {
                self.submit_local_chat();
            }
            return true;
        }
        if pressed_key(event) == Some(CHAT_KEY) && self.local_chat_available() {
            self.multiplayer.presence.draft = Some(String::new());
            self.input_handler.clear_gameplay_inputs();
            self.game.reset_timing();
            self.sync_mouse_capture();
            return true;
        }
        false
    }

    fn local_chat_available(&self) -> bool {
        self.multiplayer.presence.peer.is_some() && self.local_play_overlay_available()
    }

    pub(in crate::game::app) fn reconcile_local_chat(&mut self) {
        if self.multiplayer.presence.roster.is_some() && !self.local_roster_available() {
            self.multiplayer.presence.roster = None;
        }
        if self.multiplayer.presence.draft.is_some() && !self.local_chat_available() {
            self.close_local_chat();
        }
    }

    pub(in crate::game::app) fn close_local_chat(&mut self) {
        if self.multiplayer.presence.draft.take().is_some() {
            self.input_handler.clear_gameplay_inputs();
            self.game.reset_timing();
            self.sync_mouse_capture();
        }
    }

    fn submit_local_chat(&mut self) {
        if !self.multiplayer.presence.can_send_chat() {
            return;
        }
        if let Some(line) = self
            .multiplayer
            .presence
            .draft
            .as_deref()
            .and_then(ChatText::parse)
        {
            let echoed = line.as_str().to_owned();
            if self.session_request(Command::Chat(line)).is_err() {
                return;
            }
            self.multiplayer.presence.chat_sent(&echoed);
            self.trace_world("multiplayer_chat_sent");
        }
        self.close_local_chat();
    }

    pub(in crate::game::app) fn exact_local_destination(
        &self,
        member: &str,
        regroup: bool,
    ) -> Result<Option<loading::Source>, String> {
        let Some(loaded) = self.current_level.as_ref() else {
            return Ok(None);
        };
        if self.prop_hunt_active() && self.shared_role().is_some() {
            return Err("Leave LAN Prop Hunt before changing maps".into());
        }
        if loaded.level.id != member
            && self.game.entities().has_horde()
            && self.shared_role().is_some()
        {
            return Err("Leave LAN Zombie Horde before changing maps".into());
        }
        if self.multiplayer.presence.peer.is_none()
            && self
                .multiplayer
                .joined_archive
                .as_ref()
                .is_none_or(|archive| archive.path != loaded.entry.path)
        {
            return Ok(None);
        }
        if !regroup
            && !loaded
                .level
                .transitions
                .iter()
                .any(|target| target == member)
        {
            return Err("This map has no link to that multiplayer destination".into());
        }
        let revision = self
            .checkpoints
            .live_revision
            .as_ref()
            .ok_or("The shared package revision is unavailable")?;
        let mut entry = loaded.entry.clone();
        member.clone_into(&mut entry.id);
        let canonical = std::fs::canonicalize(&entry.path).map_err(|error| error.to_string())?;
        let destination = revision.inspect_related(&canonical, member)?;
        Ok(Some(loading::Source::exact_at(
            entry,
            destination,
            canonical,
        )))
    }

    pub(in crate::game::app) fn begin_local_travel(&mut self, member: &str, regroup: bool) {
        self.cancel_pending_host_join();
        if self.multiplayer.presence.peer.is_some()
            && self
                .current_level
                .as_ref()
                .is_some_and(|loaded| loaded.entry.id != member)
        {
            self.multiplayer.presence.travel = Some((self.load_generation, regroup));
        }
    }

    pub(in crate::game::app) fn finish_local_travel(&mut self, generation: u64) {
        let Some((request, regroup)) = self.multiplayer.presence.travel.take() else {
            return;
        };
        if request != generation {
            return;
        }
        self.retire_player_wave();
        // The renderer retired the previous visit's actors with its world.
        self.multiplayer.remote_scene = None;
        self.multiplayer.last_scene = None;
        self.clear_local_horde_replica();
        self.multiplayer.horde_actions.clear();
        if self.shared_role() == Some(crate::game::multiplayer::Role::Guest) {
            self.multiplayer.world.local_epoch =
                self.multiplayer.world.local_epoch.saturating_add(1);
            self.multiplayer.world.reset_baseline();
        }
        if let Some(loaded) = self.current_level.as_ref() {
            let member = &loaded.entry.id;
            let travel = self.session_request(Command::Travel {
                member: member.clone(),
                regroup,
            });
            if let Err(error) =
                travel.and_then(|()| self.session_request(Command::Arrived(member.clone())))
            {
                self.local_gameplay_error(error);
            }
        }
    }

    pub(in crate::game::app) fn request_local_regroup(&mut self) {
        if self.prop_hunt_active() {
            return;
        }
        if self.multiplayer.presence.regroup != RegroupRequest::Idle {
            return;
        }
        match self.session_request(Command::Regroup) {
            Ok(()) => {
                self.multiplayer.presence.regroup = RegroupRequest::Waiting;
                self.ui_state
                    .set_status("Waiting for the host's map...", false);
            }
            Err(error) => self.ui_state.set_status(error, false),
        }
    }

    pub(in crate::game::app) fn apply_local_regroup(&mut self, member: Option<&str>) {
        let wants_regroup = self.multiplayer.presence.regroup == RegroupRequest::Waiting
            && self.game.app_state() == AppState::Paused
            && self.load_intent.is_none();
        if wants_regroup {
            match self.regroup_world(member) {
                Ok(true) => {
                    self.multiplayer.presence.regroup = RegroupRequest::Idle;
                    return;
                }
                Ok(false) => {}
                Err(error) => self.ui_state.set_status(error, false),
            }
        }
        self.multiplayer.presence.regroup = RegroupRequest::Declining;
        self.reconcile_local_regroup();
    }

    pub(in crate::game::app) fn reconcile_local_regroup(&mut self) {
        if self.multiplayer.presence.regroup == RegroupRequest::Waiting
            && (self.game.app_state() != AppState::Paused || self.load_intent.is_some())
        {
            self.multiplayer.presence.regroup = RegroupRequest::Dismissed;
        }
        if self.multiplayer.presence.regroup == RegroupRequest::Declining
            && self.session_request(Command::DeclineRegroup).is_ok()
        {
            self.multiplayer.presence.regroup = RegroupRequest::Idle;
        }
    }

    fn regroup_world(&mut self, member: Option<&str>) -> Result<bool, String> {
        let target = member.ok_or("The host is traveling. Try regrouping again shortly.")?;
        if self
            .current_level
            .as_ref()
            .is_some_and(|loaded| loaded.entry.id == target)
        {
            return Err("You and the host are already on the same map.".into());
        }
        let source = self
            .exact_local_destination(target, true)?
            .ok_or("The shared package is unavailable")?;
        self.checkpoints.resume = None;
        if self.try_request_load(source, LoadIntent::Play) {
            self.begin_local_travel(target, true);
            return Ok(true);
        }
        Ok(false)
    }
}
