//! SDL input, focus and routing to gameplay, prompts and menus.

use super::{
    AppState, Event, FrameLoop, InputHandler, Keycode, LoadIntent, StartupPhase, WindowEvent,
    flashlight, input, keycode_to_str, ui,
};

impl FrameLoop<'_> {
    pub(super) fn reconcile_cinematic_input(&mut self) {
        let token = self.game.entities().cinematic_token();
        if self.cinematic_token != token {
            self.cinematic_token = token;
            self.input_handler.clear_gameplay_inputs();
            self.items.input.invalidate();
            self.items.target = None;
            let _changed = self.game.reconcile_cinematic_control();
            self.reset_movement_audio();
            self.trace_world(if token.is_some() {
                "cinematic_acquired"
            } else {
                "cinematic_released"
            });
        }
    }

    /// Pumps the SDL event queue for this frame.
    pub(super) fn pump_events(&mut self) {
        while let Some(event) = self.event_pump.poll_event() {
            if !self.handle_event(&event) {
                break;
            }
        }
    }

    /// Reconciles SDL's relative mouse mode with the game state.
    ///
    /// Relative mode is on exactly while gameplay is active and the window has
    /// focus: every menu, the pause screen and a focus loss release the cursor,
    /// and regaining focus while Playing captures it again. The cursor is never
    /// warped. SDL is polled for the real state rather than caching what the
    /// last call asked for: a platform can drop relative mode on its own (a
    /// focus change, an OS capture change), and the mode is re-asserted on the
    /// next frame whenever it differs from the desired one.
    pub(super) fn sync_mouse_capture(&mut self) {
        let chatting = self.multiplayer.presence.draft.is_some();
        let desired = !self.console.is_open()
            && !chatting
            && ((self.load_intent.is_none() && self.game.app_state() == AppState::Playing)
                || self.renderer.transition_frozen())
            && self.window_focused;
        let captured = self.sdl.mouse().relative_mouse_mode(self.window);
        if !desired || !captured {
            self.items.input.invalidate();
        }
        if captured != desired {
            self.sdl
                .mouse()
                .set_relative_mouse_mode(self.window, desired);
        }
        let text_input = self.video_subsystem.text_input();
        let wants_text =
            (chatting || self.console.is_open() || self.ui_state.multiplayer_name_draft.is_some())
                && self.window_focused;
        if text_input.is_active(self.window) != wants_text {
            if wants_text {
                text_input.start(self.window);
            } else {
                text_input.stop(self.window);
            }
        }
        if self.sdl.mouse().is_cursor_showing() == desired {
            self.sdl.mouse().show_cursor(!desired);
        }
    }

    fn handle_graphics_key_release(&mut self, event: &Event) -> bool {
        matches!(self.load_intent, Some(LoadIntent::Graphics))
            && self.load_return_state == AppState::Playing
            && self.game.app_state() == AppState::Paused
            && self.window_focused
            && self
                .input_handler
                .handle_graphics_key_release(event, &self.settings.bindings)
    }

    fn handle_menu_window_event(&mut self, event: &Event) -> bool {
        if let Event::Display {
            timestamp: _,
            display: _,
            display_event: _,
        } = event
        {
            self.display_refresh_due = true;
            return true;
        }
        if let Event::Window {
            win_event,
            timestamp: _,
            window_id: _,
        } = event
        {
            if matches!(win_event, WindowEvent::DisplayChanged(_)) {
                self.display_refresh_due = true;
            }
            if matches!(win_event, WindowEvent::FocusLost | WindowEvent::FocusGained) {
                self.items
                    .input
                    .focus_changed(self.event_pump.mouse_state().left());
            }
            if matches!(win_event, WindowEvent::FocusLost) {
                self.window_focused = false;
                self.multiplayer.presence.roster = None;
                self.finish_volume_drag();
                self.game.reset_timing();
                self.close_console();
                // A key released while another window had focus may never
                // deliver its KeyUp. Releasing everything keeps a held Jump,
                // Crouch or Interact from surviving the refocus.
                self.input_handler.clear_gameplay_inputs();
            } else if matches!(win_event, WindowEvent::FocusGained) {
                self.window_focused = true;
                self.game.reset_timing();
                self.ui_state
                    .pointer
                    .focus(self.event_pump.mouse_state().left());
            }
            self.ui_state.pointer.invalidate();
            self.sync_mouse_capture();
            return true;
        }

        false
    }

    const fn display_input_confirms(event: &Event) -> bool {
        matches!(
            event,
            Event::KeyDown {
                timestamp: _,
                window_id: _,
                keycode: _,
                scancode: _,
                keymod: _,
                repeat: false,
                which: _,
                raw: _,
            } | Event::MouseButtonDown {
                timestamp: _,
                window_id: _,
                which: _,
                mouse_btn: _,
                clicks: _,
                x: _,
                y: _,
            }
        )
    }

    /// Handles one SDL event; returns `false` when the pump should stop.
    pub(super) fn handle_event(&mut self, event: &Event) -> bool {
        self.observe_item_mouse(event);
        self.update_display_confirmation();
        if self.display_confirmation.is_some() && Self::display_input_confirms(event) {
            if input::pressed_key(event) == Some(Keycode::Escape) {
                self.revert_display_mode();
            } else {
                self.confirm_display_mode();
            }
            return true;
        }
        if self.release_local_roster(event) {
            return true;
        }
        if let Some(received) = self
            .actions
            .as_ref()
            .and_then(|actions| actions.receive(event))
        {
            if self.prop_hunt_active() && !received.action.available_during_round() {
                return true;
            }
            return self.handle_scripted_action(received);
        }

        if let Event::Quit { timestamp: _ } = event {
            self.game.stop();
            return false;
        }

        if self.handle_menu_window_event(event) {
            return true;
        }

        if self.map_import.busy() {
            return true;
        }

        if self.handle_menu_pointer(event) {
            return true;
        }

        if !self.window_focused || self.ui_state.volume_drag_active() {
            return true;
        }

        // During an explicit startup load, the preparation screen owns input.
        if self.startup != StartupPhase::Ready {
            return true;
        }

        if self.load_intent.is_some()
            && matches!(
                event,
                Event::KeyDown {
                    keycode: Some(Keycode::Escape),
                    repeat: false,
                    timestamp: _,
                    window_id: _,
                    scancode: _,
                    keymod: _,
                    which: _,
                    raw: _
                }
            )
        {
            // A graphics transition owns no screen and blocks nothing, so
            // Escape backs out of whatever screen is showing (or resumes the
            // game) and leaves the transition running; it must never rewrite
            // the player's saved selection with a rolled-back value. A level
            // load is still cancellable.
            if !matches!(self.load_intent, Some(LoadIntent::Graphics)) {
                self.cancel_loading();
                return true;
            }
        }

        // A map load has one Cancel action; keyboard and pointer cannot
        // start another operation behind the loading panel.
        if self.ui_state.loading_map || self.handle_outcome_event(event) {
            return true;
        }

        // Rebinding consumes keyboard input before overlay/menu/gameplay keys.
        if let Some(action) = self.ui_state.rebinding_action {
            self.handle_rebinding_event(event, action);
            return true;
        }

        if self.handle_multiplayer_name_event(event)
            || self.handle_local_chat(event)
            || self.handle_graphics_key_release(event)
            || self.handle_console_event(event)
            || self.handle_menu_details_key(event)
            || self.local_roster_key(event)
        {
            return true;
        }

        // Development diagnostics share the normal native capture path and
        // never request a level rebuild or alter the player's settings.
        #[cfg(feature = "visual-diagnostics")]
        if !self.prop_hunt_active() && self.handle_visual_diagnostic_event(event) {
            return true;
        }

        // Performance overlay toggle with '-' key (hidden by default, reserved
        // so it can never also be a gameplay binding)
        if let Event::KeyDown {
            keycode: Some(Keycode::Minus | Keycode::KpMinus),
            repeat: false,
            timestamp: _,
            window_id: _,
            scancode: _,
            keymod: _,
            which: _,
            raw: _,
        } = event
        {
            let visible = !self.perf_overlay.is_visible();
            self.sync_gpu_timing(visible);
            self.perf_overlay.set_visible(visible);
            return true;
        }

        self.handle_player_or_menu_event(event)
    }

    fn handle_player_or_menu_event(&mut self, event: &Event) -> bool {
        // Modals own navigation independently of gameplay bindings.
        if self.game.app_state() == AppState::Playing && !self.ui_state.status_is_error {
            // 3. Gameplay active (AppState::Playing)
            if let Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                which: _,
                raw: _,
            } = event
            {
                self.input_handler.clear_gameplay_inputs();
                self.multiplayer.presence.roster = None;
                self.game.handle_escape(); // Opens Pause menu
            } else if !self.gameplay_controls_blocked() {
                if self.prop_hunt_active() || !self.handle_tool_key(event) {
                    if self.presentation.pending_input.is_some()
                        && self.gameplay_active()
                        && crate::game::input::pressed_control(event, &self.settings.bindings)
                            .is_some()
                        && let Some(id) = self.presentation.pending_input.take()
                    {
                        self.trace.mark("input_accepted", id);
                    }
                    self.input_handler
                        .handle_gameplay_event(event, &self.settings.bindings);
                }
            } else if self.game.can_retry_after_death() {
                self.input_handler
                    .handle_gameplay_event(event, &self.settings.bindings);
            } else {
                self.input_handler.clear_gameplay_inputs();
            }
            if Self::is_mouse_motion(event) {
                return true;
            }
        } else if let Some(nav) = InputHandler::poll_menu_nav_event(event) {
            self.ui_state.pointer.keyboard();
            self.handle_menu_nav(nav);
        }
        self.sync_menu_pointer();
        self.sync_mouse_capture();
        true
    }

    fn handle_menu_details_key(&mut self, event: &Event) -> bool {
        if self.ui_state.resume_offer.is_none()
            && self.game.app_state() == AppState::LevelSelect
            && !self.ui_state.status_is_modal()
            && !self.ui_state.loading_map
            && matches!(
                event,
                Event::KeyDown {
                    keycode: Some(Keycode::Tab),
                    repeat: false,
                    timestamp: _,
                    window_id: _,
                    scancode: _,
                    keymod: _,
                    which: _,
                    raw: _
                }
            )
        {
            self.ui_state.details_open = (self.ui_state.details_open.is_none()
                && self.ui_state.level_select_idx < self.ui_state.level_entries.len())
            .then_some(());
            self.ui_state.description_page = 0;
            self.ui_state.pointer.invalidate();
            return true;
        }
        false
    }

    fn handle_guidance_event(&mut self, event: &Event) -> bool {
        if self.message.is_none() {
            return false;
        }

        if let Event::KeyDown {
            keycode: Some(key),
            repeat: false,
            timestamp: _,
            window_id: _,
            scancode: _,
            keymod: _,
            which: _,
            raw: _,
        } = event
        {
            let rows = self
                .message
                .as_ref()
                .map_or(0, |(_, lines)| ui::wrap_guidance(lines).len());
            match ui::guidance_navigation(*key, self.message_page, rows) {
                ui::GuidanceNavigation::Page(page) => {
                    self.message_page = page;
                    return true;
                }
                ui::GuidanceNavigation::Ignored => return true,
                ui::GuidanceNavigation::Dismiss => {}
            }
            self.message = None;

            self.input_handler.clear_gameplay_inputs();
            self.items.input.invalidate();
            self.game.reset_timing();
            self.trace_world("guidance_dismissed");
        }
        true
    }

    fn handle_outcome_event(&mut self, event: &Event) -> bool {
        self.reconcile_local_chat();
        if crate::game::input::pressed_key(event) == Some(Keycode::Escape)
            && self.game.app_state() == AppState::Playing
            && self.message.is_none()
            && self.outcome.is_none()
            && !self.console.is_open()
            && self.cinematic_controls_blocked()
        {
            self.game.entities_mut().cancel_cinematic();
            self.effective_camera = None;
            self.subtitles.clear();
            self.reconcile_cinematic_input();
            self.publish_frame_camera();
            self.trace_world("cinematic_closed");
            return true;
        }
        if crate::game::input::pressed_key(event) == Some(Keycode::F1)
            && self.game.app_state() == AppState::Playing
            && self.outcome.is_none()
            && self.message.is_none()
            && self.multiplayer.presence.draft.is_none()
            && !self.gameplay_controls_blocked()
        {
            self.subtitles.guidance_requested = Some(());
            self.game.request_hint();
            let _transition_accepted = self.apply_world_commands(false);
            return true;
        }
        let cinematic = self.cinematic_controls_blocked();
        if self.game.app_state() == AppState::Playing
            && self.message.is_none()
            && self.outcome.is_none()
            && !self.console.is_open()
            && self.multiplayer.presence.draft.is_none()
            && crate::game::input::pressed_key(event)
                .is_some_and(|key| self.subtitles.navigate(key, cinematic))
        {
            return true;
        }
        if self.handle_guidance_event(event) {
            return true;
        }
        if self.outcome.is_some() {
            if let Event::KeyDown {
                keycode: Some(Keycode::Return),
                repeat: false,
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                which: _,
                raw: _,
            } = event
            {
                self.outcome = None;
                self.game.reset_to_spawn();
                self.synchronize_physical_player();
                let groups = self.current_level.as_ref().map_or_default(|loaded| {
                    loaded
                        .level
                        .props
                        .iter()
                        .filter_map(|prop| {
                            prop.physics.as_ref().and_then(|p| p.reset_group.clone())
                        })
                        .collect::<std::collections::BTreeSet<_>>()
                });
                for group in groups {
                    self.reset_item_group(&group);
                }
                self.flashlight = flashlight::Power::Off;
                self.input_handler.clear_gameplay_inputs();
                self.reconcile_gameplay_reset();
                self.trace_world("run_restarted");
            } else if let Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                which: _,
                raw: _,
            } = event
            {
                self.outcome = None;
                self.goto(AppState::MainMenu);
            }
            return true;
        }

        false
    }

    /// Consumes the reserved development selector key after rebinding.
    #[cfg(feature = "visual-diagnostics")]
    fn handle_visual_diagnostic_event(&mut self, event: &Event) -> bool {
        if let Event::KeyDown {
            keycode: Some(Keycode::F8),
            repeat: false,
            timestamp: _,
            window_id: _,
            scancode: _,
            keymod: _,
            which: _,
            raw: _,
        } = event
        {
            self.renderer.cycle_visual_diagnostic();
            true
        } else {
            false
        }
    }

    /// Handles a key while the Controls screen is waiting for a binding.
    fn handle_rebinding_event(&mut self, event: &Event, action: &str) {
        if let Some(key) = input::pressed_key(event) {
            if key == Keycode::Escape {
                self.ui_state.cancel_rebinding();
            } else {
                let key_str = keycode_to_str(key);
                match self.settings.bindings.set_key(action, &key_str) {
                    Ok(()) => {
                        let label = crate::game::settings::action_label(action);
                        self.ui_state
                            .set_status(format!("Bound {label} to [{key_str}]"), false);
                        self.save_settings();
                    }
                    Err(err) => {
                        self.ui_state.set_status(err, true);
                    }
                }
                self.ui_state.rebinding_action = None;
            }
        }
    }
}
