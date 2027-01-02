//! Small native-loop adapter. The physics world owns simulation and held-item
//! state; the renderer owns cached models, materials, culling and illumination.
use std::io::Write;
use std::time::Instant;

use glam::Vec3;

use super::FrameLoop;
use crate::engine::{
    level::LevelDef,
    physics::{AimedItemAction, ContactHistory, PlayerContext},
    scene::GestureKind,
};
use crate::game::session::audio::Handling;
use crate::game::{AppState, session::CarriedItemTarget};

#[derive(Clone, Copy)]
pub enum InteractionTarget {
    Item { key: u64, distance: f32 },
    Activate { key: u64, distance: f32 },
    World { index: usize, distance: f32 },
    RepairBoard(crate::game::zombie_horde::RepairTarget),
    Drop { key: u64 },
}

/// Presentation consumes the same resolved target as Interact. Ownership wins
/// over a stale target on the exact pickup frame, so carrying never shows a hand.
const fn interaction_hand_visible(target: Option<InteractionTarget>, held: Option<u64>) -> bool {
    held.is_none()
        && matches!(
            target,
            Some(
                InteractionTarget::Item {
                    key: _,
                    distance: _
                } | InteractionTarget::Activate {
                    key: _,
                    distance: _
                } | InteractionTarget::World {
                    index: _,
                    distance: _
                }
            )
        )
}

pub struct Items {
    pub world: crate::engine::physics::ItemWorld,
    pub authored: Vec<(u64, String, String)>,
    pub(super) miniatures: Option<super::mannequin_bowling::Rack>,
    trigger_bodies: Vec<crate::engine::physics::ItemTriggerBody>,
    pub input: crate::game::app::item_input::CarryInput,
    pub target: Option<InteractionTarget>,
    pub captures: std::collections::VecDeque<String>,
    pub quit_after_captures: bool,
    log: Option<std::fs::File>,
    release_blocked: bool,
    simulation_delta: Option<f32>,
    trace_bodies: bool,
    pub(super) carry: super::carry_runtime::CarryRuntime,
    pub(super) pistol: crate::game::session::pistol::Scene,
}

/// Prepared on the single loading worker. Cancellation drops this entire new
/// physics world while the displayed world's simulation remains owned by Items.
pub struct PreparedItems {
    pub(super) world: crate::engine::physics::ItemWorld,
    barricades: crate::game::zombie_horde::Barricades,
    pub(super) authored: Vec<(u64, String, String)>,
    carry: super::carry_runtime::CarryRuntime,
}
impl PreparedItems {
    pub fn prepare(
        loaded: &crate::engine::loader::LoadedLevel,
        collision: &crate::game::CollisionWorld,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<Self, String> {
        let level = &loaded.level;
        let mut prepared = Self {
            world: crate::engine::physics::ItemWorld::from_installed(
                level,
                &collision.walls,
                &collision.floor,
                &collision.ceiling,
                &collision.water,
                &loaded.materials,
            ),
            authored: Vec::new(),
            barricades: crate::game::zombie_horde::Barricades::default(),
            carry: super::carry_runtime::CarryRuntime::from_level(level, &loaded.materials),
        };
        let surfaces = crate::engine::level::LevelSurfaces::new(level);
        let ids = level.prop_instance_ids();
        let catalog = loaded.catalog.assets();
        prepared
            .world
            .install_level_fixed_props(level, &surfaces, catalog, assets)?;
        let movable = level
            .props
            .iter()
            .enumerate()
            .filter(|(_, prop)| prop.is_physics_movable());
        // Resolving rigid bounds loads the whole model, including embedded
        // images. Warm those through the same bounded batches as static props.
        // Bounds checks and body insertion below still run in authored order.
        assets.prepare_textures(
            movable
                .clone()
                .filter_map(|(_, prop)| catalog.placeable(&prop.model)?.model.as_deref()),
        )?;
        // Preserve collider/body insertion order: fixed shapes preceded movable
        // bodies before preparation moved off the UI thread.
        for (index, prop) in movable {
            crate::engine::resources::checkpoint()?;
            let Some(def) = &prop.physics else {
                continue;
            };
            let (min, max) =
                crate::engine::props::rigid_model_bounds(assets, catalog, &prop.model)?;
            // A transported prop's relative Y already encodes its live world
            // pose. Sampling a historical support record again can move it
            // away from the entity. The record governs subsequent contacts.
            let id = ids.get(index).ok_or("Missing physical prop identity")?;
            let position = collision
                .world
                .handle_of(id)
                .and_then(|handle| collision.world.components().transforms.get(handle))
                .ok_or_else(|| format!("Physical prop '{id}' has no resolved pose"))?
                .position;
            let key = crate::engine::physics::prop_fracture::authored_item_key(index);
            let physics = catalog.fitted_pickup_physics(&prop.model, def);
            prepared.world.spawn_authored_oriented(
                key,
                &physics,
                (Vec3::from_array(min), Vec3::from_array(max)),
                position,
                prop.orientation(),
                prop.scale,
            )?;
            prepared.world.install_breakable(key, prop);
            prepared
                .authored
                .push((key, id.clone(), prop.model.clone()));
        }
        prepared.barricades = crate::game::zombie_horde::Barricades::prepare(
            level,
            catalog,
            assets,
            &mut prepared.world,
        )?;
        crate::engine::resources::checkpoint()?;
        Ok(prepared)
    }

    /// Read the private bodies after cargo, checkpoint and shared state restoration.
    pub(super) fn initial_draws(
        &self,
        level: &LevelDef,
    ) -> Result<Vec<crate::engine::render::InitialItem>, String> {
        let props = level
            .props
            .iter()
            .enumerate()
            .filter(|(_, prop)| prop.is_physics_movable())
            .map(|(index, prop)| {
                (
                    crate::engine::physics::prop_fracture::authored_item_key(index),
                    prop.model.as_str(),
                    prop.scale,
                    prop.occludes,
                )
            });
        let boards = self.barricades.boards().map(|board| {
            (
                board.key,
                crate::engine::level::zombie_horde::BOARD_MODEL,
                board.installed_pose.scale,
                true,
            )
        });
        props
            .chain(boards)
            .map(|(key, model, scale, occludes)| {
                let (pose, _) = self
                    .world
                    .body_pose_velocity(key)
                    .ok_or_else(|| format!("Missing prepared body for {model} ({key})"))?;
                Ok(crate::engine::render::InitialItem {
                    key,
                    model: model.to_owned(),
                    pose,
                    scale,
                    occludes,
                })
            })
            .collect()
    }
}

impl Items {
    pub(crate) fn hand_visible(&self) -> bool {
        interaction_hand_visible(self.target, self.world.held())
    }
    pub(super) fn new() -> Self {
        Self {
            world: crate::engine::physics::ItemWorld::default(),
            authored: Vec::new(),
            miniatures: None,
            trigger_bodies: Vec::new(),
            input: crate::game::app::item_input::CarryInput::default(),
            target: None,
            captures: std::collections::VecDeque::new(),
            quit_after_captures: false,
            log: open_physics_log(),
            release_blocked: false,
            simulation_delta: diagnostic_delta(),
            carry: super::carry_runtime::CarryRuntime::default(),
            pistol: crate::game::session::pistol::Scene::default(),
            trace_bodies: std::env::var("PLACES_BENCH").as_deref() == Ok("1")
                && std::env::var("PLACES_PHYSICS_TRACE").as_deref() == Ok("1"),
        }
    }
}

pub(super) fn player_context(game: &crate::game::Game) -> PlayerContext {
    game.physical_player_context()
}

fn diagnostic_delta() -> Option<f32> {
    if std::env::var("PLACES_BENCH").as_deref() != Ok("1") {
        return None;
    }
    std::env::var("PLACES_PHYSICS_FIXED_DELTA_SECONDS")
        .ok()?
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0 && *value <= 1.0)
}

fn open_physics_log() -> Option<std::fs::File> {
    let path = std::env::var_os("PLACES_PHYSICS_LOG")?;
    let mut file = std::fs::File::create(path).ok()?;
    writeln!(file, "frame,body_count,dormant_bodies,active_bodies,sleeping_bodies,substeps,clamped_seconds,step_millis,item_update_millis,state,console_open").ok()?;
    Some(file)
}

impl FrameLoop<'_> {
    pub(super) fn unload_items(&mut self) {
        self.items.world = crate::engine::physics::ItemWorld::default();
        self.items.authored = Vec::new();
        self.items.miniatures = None;
        self.items.trigger_bodies = Vec::new();
        self.items.carry = super::carry_runtime::CarryRuntime::default();
        self.items.pistol = crate::game::session::pistol::Scene::default();
        self.items.input.invalidate();
        self.items.target = None;
        self.items.release_blocked = false;
    }

    pub(super) fn activate_item_group(&mut self, group: &str) {
        if self.carry_group_command_blocked(group) {
            return;
        }
        match self.items.world.activate_group(group) {
            Ok(report) => self.trace.record(
                "physics_group_activated",
                self.load_generation,
                &serde_json::json!({"group":group,"activated_count":report.activated_count})
                    .to_string(),
            ),
            Err(error) => {
                crate::engine::logging::event(format!(
                    "[physics] activation `{group}` refused: {error}"
                ));
                self.trace.record(
                    "physics_group_activation_blocked",
                    self.load_generation,
                    &serde_json::json!({"group":group,"reason":error}).to_string(),
                );
            }
        }
    }

    pub(super) fn reset_item_group(&mut self, group: &str) {
        if self.carry_group_command_blocked(group) {
            return;
        }
        self.synchronize_physical_player();
        let before = self.bench.enabled().then(|| self.items.world.snapshots());
        let held_before = self.items.world.held();
        match self.reset_physical_group(group) {
            Ok(report) => {
                if report.released_held.is_some() {
                    self.items.input.invalidate();
                }
                self.items.target = None;
                self.trace.record("physics_group_reset", self.load_generation, &serde_json::json!({"group":group,"reset_count":report.reset_count,"released_held":report.released_held}).to_string());
            }
            Err(error) => {
                crate::engine::logging::event(format!(
                    "[physics] reset `{group}` refused: {error}"
                ));
                self.trace.record(
                    "physics_group_reset_blocked",
                    self.load_generation,
                    &serde_json::json!({"group":group,"reason":error,"before":before,
                        "after":self.bench.enabled().then(||self.items.world.snapshots()),
                        "held_before":held_before,"held_after":self.items.world.held()})
                    .to_string(),
                );
            }
        }
    }
    pub(super) fn refresh_interaction_target(&mut self) {
        self.items.target = None;
        if self.game.app_state() != AppState::Playing
            || self.console.is_open()
            || !self.window_focused
            || self.load_intent.is_some()
        {
            return;
        }
        let noclip = self.game.noclip_enabled();
        if !noclip && self.items.world.held().is_some() {
            self.synchronize_physical_player();
            self.items.target = self
                .game
                .carried_item_target(&self.items.world)
                .map(|target| match target {
                    CarriedItemTarget::World { index, distance } => {
                        InteractionTarget::World { index, distance }
                    }
                    CarriedItemTarget::Repair(repair) => InteractionTarget::RepairBoard(repair),
                    CarriedItemTarget::Drop { key } => InteractionTarget::Drop { key },
                });
            return;
        }
        let eye = self.game.player_position;
        let view = self.game.view_direction();
        let world_target = self.game.interaction_target_hit();
        if noclip && world_target.is_none() {
            return;
        }
        // Loose props still occlude a switch in noclip, but aren't targets.
        self.synchronize_physical_player();
        let body_target = self.items.world.first_body_hit(
            eye,
            view,
            crate::engine::interact::MAX_INTERACTION_REACH_M,
        );
        if let Some((key, distance)) = body_target
            && world_target.is_none_or(|(_, entry)| distance < entry)
        {
            if noclip {
                return;
            }
            self.items.target = self
                .items
                .world
                .aimed_item_action(eye, view, key)
                .map(|action| match action {
                    AimedItemAction::Pickup => InteractionTarget::Item { key, distance },
                    AimedItemAction::Activate => InteractionTarget::Activate { key, distance },
                });
            return;
        }
        self.items.target =
            world_target.map(|(index, distance)| InteractionTarget::World { index, distance });
    }

    pub(super) fn interaction_target_snapshot(&self) -> serde_json::Value {
        match self.items.target {
            Some(InteractionTarget::Item { key, distance }) => {
                serde_json::json!({"kind":"item","key":key,"distance":distance})
            }
            Some(InteractionTarget::Activate { key, distance }) => {
                serde_json::json!({"kind":"activate_physics","key":key,"distance":distance})
            }
            Some(InteractionTarget::World { index, distance }) => {
                serde_json::json!({"kind":"world","id":self.game.interactables().items().get(index).map(|item|item.id.as_str()),"distance":distance})
            }
            Some(InteractionTarget::RepairBoard(target)) => target.snapshot(),
            Some(InteractionTarget::Drop { key }) => serde_json::json!({"kind":"drop","key":key}),
            None => serde_json::Value::Null,
        }
    }
    pub(super) fn capture_item_frame(&mut self) {
        if let Some(name) = self.items.captures.pop_front() {
            self.trace_world(&format!("native_capture:{name}"));
            let Ok(paths) = crate::engine::paths::user() else {
                return;
            };
            let path = paths.data.join(format!("{name}.png"));
            super::write_capture(self.renderer, &path);
        }
        if self.items.quit_after_captures && self.items.captures.is_empty() {
            self.game.stop();
        }
    }
    pub(super) fn apply_item_script_action(&mut self, action: &crate::game::app::actions::Action) {
        match action {
            crate::game::app::actions::Action::Activate { id } => self.scripted_activate_actor(id),
            crate::game::app::actions::Action::AimItem { id } => self.scripted_aim_item(id),
            crate::game::app::actions::Action::Player {
                position,
                yaw,
                pitch,
            } => self.scripted_player_position(*position, *yaw, *pitch),
            crate::game::app::actions::Action::ItemPose {
                id,
                position,
                rotation,
            } => self.scripted_item_pose(id, *position, *rotation),
            crate::game::app::actions::Action::ItemVelocity {
                id,
                linear,
                angular,
            } => {
                let accepted = self.scripted_item_key(id).is_some_and(|key| {
                    self.items.world.set_fixture_velocity(
                        key,
                        Vec3::from_array(*linear),
                        Vec3::from_array(*angular),
                    )
                });
                if !accepted {
                    self.fatal_error = Some(format!("Native item velocity refused for `{id}`"));
                    self.game.stop();
                }
            }
            crate::game::app::actions::Action::Mouse {
                button: _,
                pressed,
                recapture,
            } => self.scripted_item_mouse(*pressed, *recapture),
            crate::game::app::actions::Action::Fixture { id, on } => {
                let _report = self.game.dispatch_actions(
                    &[crate::engine::level::ActionDef::SetLight {
                        target: Some(id.clone()),
                        on: *on,
                    }],
                    None,
                );
            }
            crate::game::app::actions::Action::Load { level: _ }
            | crate::game::app::actions::Action::NavigationGoal { id: _, position: _ }
            | crate::game::app::actions::Action::Audio(_)
            | crate::game::app::actions::Action::Escape {}
            | crate::game::app::actions::Action::ConsoleEnabled { enabled: _ }
            | crate::game::app::actions::Action::Key {
                key: _,
                pressed: _,
                repeat: _,
            }
            | crate::game::app::actions::Action::Text { text: _, submit: _ }
            | crate::game::app::actions::Action::AimEntity {
                id: _,
                yaw_offset_degrees: _,
            }
            | crate::game::app::actions::Action::Capture { name: _ }
            | crate::game::app::actions::Action::Checkpoint { name: _ }
            | crate::game::app::actions::Action::SaveCheckpoint { name: _ }
            | crate::game::app::actions::Action::ResumeCheckpoint {}
            | crate::game::app::actions::Action::Resize {
                width: _,
                height: _,
            }
            | crate::game::app::actions::Action::Quality { level: _ }
            | crate::game::app::actions::Action::Lighting { quality: _ }
            | crate::game::app::actions::Action::LowLighting { enabled: _ }
            | crate::game::app::actions::Action::CausticsSource {
                id: _,
                on: _,
                intensity: _,
                color: _,
            }
            | crate::game::app::actions::Action::CausticsWater {
                index: _,
                tint: _,
                speed: _,
                strength: _,
            }
            | crate::game::app::actions::Action::View { yaw: _, pitch: _ }
            | crate::game::app::actions::Action::ViewAt { position: _ }
            | crate::game::app::actions::Action::Focus { focused: _ }
            | crate::game::app::actions::Action::Health {
                target: _,
                change: _,
            }
            | crate::game::app::actions::Action::HealthRules { rules: _ }
            | crate::game::app::actions::Action::Quit {}
            | crate::game::app::actions::Action::Ragdoll { id: _, enabled: _ } => {}
        }
    }

    fn scripted_activate_actor(&mut self, id: &str) {
        let index = self
            .game
            .interactables()
            .items()
            .iter()
            .position(|item| item.id == id && item.enabled);
        if let Some(actor_index) = index {
            let _report = self.game.dispatch_interaction_at(Some(actor_index));
        } else {
            self.fatal_error = Some(format!("Native actor activation refused for `{id}`"));
            self.game.stop();
        }
    }

    fn scripted_aim_item(&mut self, id: &str) {
        if let Some(target) = self
            .scripted_item_key(id)
            .and_then(|key| self.items.world.body_center(key))
        {
            let direction = Vec3::new(
                target.x - self.game.player_position.x,
                target.y - self.game.player_position.y,
                target.z - self.game.player_position.z,
            );
            self.game.player_yaw = direction.x.atan2(-direction.z);
            self.game.player_pitch = direction
                .y
                .atan2(direction.x.hypot(direction.z))
                .clamp(-85_f32.to_radians(), 85_f32.to_radians());
        } else {
            self.fatal_error = Some(format!("Native item aim refused for `{id}`"));
            self.game.stop();
        }
    }

    fn scripted_item_key(&self, id: &str) -> Option<u64> {
        self.items
            .authored
            .iter()
            .find_map(|(key, authored_id, _)| (authored_id == id).then_some(*key))
            .or_else(|| self.console_runtime.given_key(id))
    }

    pub(super) fn item_lighting_snapshots(&self) -> Vec<serde_json::Value> {
        self.items
            .world
            .snapshots()
            .iter()
            .filter_map(|body| self.renderer.runtime_model_lighting_snapshot(body.key))
            .collect()
    }

    pub(super) fn observe_item_mouse(&mut self, event: &sdl3::event::Event) {
        let pressed = if let sdl3::event::Event::MouseButtonDown {
            mouse_btn: sdl3::mouse::MouseButton::Left,
            timestamp: _,
            window_id: _,
            which: _,
            clicks: _,
            x: _,
            y: _,
        } = event
        {
            true
        } else if let sdl3::event::Event::MouseButtonUp {
            mouse_btn: sdl3::mouse::MouseButton::Left,
            timestamp: _,
            window_id: _,
            which: _,
            clicks: _,
            x: _,
            y: _,
        } = event
        {
            false
        } else {
            return;
        };
        self.items.input.mouse_button(
            pressed,
            crate::game::app::item_input::MouseContext {
                gameplay: self.game.app_state() == AppState::Playing
                    && !self.cinematic_controls_blocked()
                    && self.window_focused
                    && !self.console.is_open()
                    && self.load_intent.is_none(),
                captured: self.sdl.mouse().relative_mouse_mode(self.window),
                held: self.items.world.held(),
            },
        );
    }

    pub(super) fn scripted_item_mouse(&mut self, pressed: bool, recapture: bool) {
        if recapture && pressed {
            self.sdl.mouse().set_relative_mouse_mode(self.window, false);
        }
        let event = if pressed {
            sdl3::event::Event::MouseButtonDown {
                timestamp: 0,
                window_id: self.window.id(),
                which: 0,
                mouse_btn: sdl3::mouse::MouseButton::Left,
                clicks: 1,
                x: 0.0,
                y: 0.0,
            }
        } else {
            sdl3::event::Event::MouseButtonUp {
                timestamp: 0,
                window_id: self.window.id(),
                which: 0,
                mouse_btn: sdl3::mouse::MouseButton::Left,
                clicks: 1,
                x: 0.0,
                y: 0.0,
            }
        };
        let _handled = self.handle_event(&event);
    }

    pub(super) fn scripted_item_pose(&mut self, id: &str, position: [f32; 3], rotation: [f32; 4]) {
        let key = self.scripted_item_key(id);
        let accepted = key.is_some_and(|body_key| {
            self.items.world.set_fixture_pose(
                body_key,
                crate::engine::physics::ItemPose {
                    position: Vec3::from_array(position),
                    rotation: glam::Quat::from_array(rotation),
                },
            )
        });
        if !accepted {
            self.fatal_error = Some(format!("Native item pose refused for `{id}`"));
            self.game.stop();
        }
    }

    pub(super) fn dispatch_player_interactions(&mut self) {
        if self.outcome.is_some() || self.message.is_some() || self.cinematic_controls_blocked() {
            self.items.input.invalidate();
            self.items.target = None;
            let _pressed = self.game.take_interact_press();
            return;
        }
        self.refresh_interaction_target();
        let allowed = self.game.app_state() == AppState::Playing
            && self.window_focused
            && !self.console.is_open()
            && self.load_intent.is_none()
            && !self.game.noclip_enabled();
        if allowed && !self.game.player_is_dead() && !self.game.is_horde_guest() {
            let audio = &mut self.audio;
            let trace = &mut self.trace;
            self.items
                .pistol
                .collect(self.game, self.renderer, |position| {
                    let played = audio
                        .play_pistol(crate::game::session::pistol::Cue::Pickup, Some(position));
                    if trace.will_record("pistol_pickup") {
                        trace.record(
                            "pistol_pickup",
                            self.load_generation,
                            &serde_json::json!({
                                "position":position.to_array(), "sound_played":played,
                            })
                            .to_string(),
                        );
                    }
                });
        }
        self.dispatch_tool_click(allowed && !self.game.player_is_dead());
        let raw_click = self.items.input.take_world_click(allowed);
        let elevator_target = self.items.target.is_some_and(|target| match target {
            InteractionTarget::World { index, distance: _ } => self
                .game
                .interactables()
                .get(index)
                .is_some_and(|item| item.id.starts_with("@elevator:")),
            InteractionTarget::Item {
                key: _,
                distance: _,
            }
            | InteractionTarget::Activate {
                key: _,
                distance: _,
            }
            | InteractionTarget::RepairBoard(_)
            | InteractionTarget::Drop { key: _ } => false,
        });
        let held_click = self
            .items
            .input
            .take_elevator_click(allowed && elevator_target);
        let button_click = elevator_target && (raw_click || held_click);
        if (self.game.take_interact_press() || button_click) && self.window_focused {
            self.dispatch_interaction();
        }
        if let Some(key) = self.items.input.take_throw(allowed)
            && self.items.world.held() == Some(key)
        {
            self.synchronize_physical_player();
            self.items.release_blocked = !self.game.throw_carried_item(&mut self.items.world);
            if !self.items.release_blocked {
                self.game.release_gesture(GestureKind::Throw);
                Handling::Throw.play(&mut self.audio.system, None);
            }
            self.trace_world(if self.items.release_blocked {
                "item_throw_blocked"
            } else {
                "item_thrown"
            });
        }
    }
    pub(super) fn update_player_input(&mut self) {
        if self.outcome.is_some() || self.message.is_some() {
            return;
        }
        self.apply_move_script();
        if self.try_death_retry() {
            self.items.release_blocked = false;
            return;
        }
        self.game.entities_mut().enable_horde_ragdolls();
        self.game
            .sync_horde_character_slot(self.renderer, self.reserved_horde_slots());
        self.observe_held_item();
        self.game
            .entities_mut()
            .sync_item_obstacles(&self.items.world);
        if self.window_focused
            && !self.gameplay_controls_blocked()
            && self.load_intent.is_none()
            && self.game.app_state() == crate::game::AppState::Playing
            && self
                .input_handler
                .state()
                .was_pressed(crate::game::input::Control::Flashlight)
        {
            self.flashlight.toggle();
            Handling::Flashlight.play(&mut self.audio.system, None);
            self.trace_world("flashlight_toggled");
        }
        self.request_player_wave();
        self.game.update_player_movement_with_items(
            self.input_handler.state_mut(),
            self.settings,
            &mut self.items.world,
        );
    }

    pub(super) fn scripted_player_position(&mut self, position: [f32; 3], yaw: f32, pitch: f32) {
        self.game.set_benchmark_player_position(
            Vec3::from_array(position),
            yaw.to_radians(),
            pitch.to_radians(),
        );
        self.synchronize_physical_player();
    }

    pub(super) fn synchronize_physical_player(&mut self) {
        self.items
            .world
            .sync_context(player_context(self.game), self.game.door_colliders());
    }
    pub(super) fn apply_live_scene_commands(&mut self) {
        self.finish_local_elevator_cargo();
        let transition_accepted = self.apply_world_commands(false);
        self.apply_bench_lighting_actions();
        self.update_physical_items();
        self.update_mannequin_pins();
        self.update_item_triggers(false);
        self.reconcile_gameplay_reset();
        // An accepted or reused ChangeLevel blocks later ChangeLevel commands this frame.
        let _transition_accepted = self.apply_world_commands(transition_accepted);
    }

    fn physical_player_context(&self) -> PlayerContext {
        player_context(self.game)
    }
    pub(crate) fn install_physical_items(&mut self, level: &LevelDef, prepared: PreparedItems) {
        self.items.world = prepared.world;
        self.game.barricades = prepared.barricades;
        self.items.authored = prepared.authored;
        self.items.miniatures = None;
        self.items.carry = prepared.carry;
        self.items.target = None;
        self.items.release_blocked = false;
        self.items.input = crate::game::app::item_input::CarryInput::default();
        self.restore_carry_visibility(level);
        self.items.pistol.install(level, self.renderer);
    }

    fn sync_item_trigger_demand(&mut self) {
        let instances = self
            .items
            .authored
            .iter()
            .map(|(_, instance, _)| instance.as_str())
            .chain(self.console_runtime.physical_instances());
        let capture = self.game.entities().needs_item_trigger_paths(instances);
        self.items.world.set_capture_trigger_paths(capture);
    }

    pub(super) fn update_item_triggers(&mut self, seed: bool) {
        self.sample_item_triggers(seed, None);
    }

    pub(super) fn sample_item_triggers(&mut self, seed: bool, destination: Option<&str>) {
        if seed {
            self.sync_item_trigger_demand();
        }
        let member = destination.or_else(|| {
            self.current_level
                .as_ref()
                .map(|level| level.entry.id.as_str())
        });
        self.game
            .entities_mut()
            .observe_trigger_visitors(self.multiplayer.trigger_visitors(member));
        let authored = &self.items.authored;
        let session = &self.console_runtime;
        self.game.publish_item_observations(
            &mut self.items.world,
            &mut self.items.trigger_bodies,
            |key| item_identity(key, authored, session),
            seed,
        );
    }

    pub(super) fn sync_item_contact_history(&mut self) {
        // Any world-event snapshot can include both histories even with
        // per-frame body tracing disabled. The trace sink can fail at runtime.
        let demand = if self.trace.is_recording() {
            ContactHistory::PairsAndImpulses
        } else if self
            .items
            .miniatures
            .as_ref()
            .is_some_and(super::mannequin_bowling::Rack::has_standing_pin)
        {
            ContactHistory::Impulses
        } else {
            ContactHistory::None
        };
        self.items.world.set_contact_history(demand);
    }

    pub(crate) fn update_physical_items(&mut self) {
        let delta = if self.simulation_active() {
            self.items
                .simulation_delta
                .unwrap_or_else(|| self.visual_delta_seconds())
        } else {
            0.0
        };
        self.advance_tool_strike();
        self.sync_player_mannequin(delta);
        let started = Instant::now();
        let context = self.physical_player_context();
        self.items.world.sync_water(&self.game.water);
        self.items.world.sync_escalators(
            self.game.entities().escalators(),
            if delta > 0.0 {
                self.game.entities().escalator_frame_seconds()
            } else {
                0.0
            },
        );
        self.sync_item_trigger_demand();
        self.sync_item_contact_history();
        self.items.world.step_with_player_velocity(
            delta,
            context,
            self.game.door_colliders(),
            self.game.airborne_velocity(),
        );
        self.renderer
            .sync_prop_fractures(&mut self.items.world, |position| {
                let _played = crate::game::session::audio::play_bottle_shatter(
                    &mut self.audio.system,
                    position,
                );
            });
        for recovery in self.items.world.take_recoveries() {
            if recovery.released_held {
                self.items.input.invalidate();
                self.items.target = None;
            }
            if recovery.outcome == crate::engine::physics::RecoveryOutcome::Suspended {
                let _hidden = self.renderer.set_runtime_model_visible(recovery.key, false);
                self.console_runtime
                    .hide_suspended_visual(recovery.key, self.renderer);
            }
            crate::engine::logging::event(format!(
                "[physics] item {} recovery: {:?} ({:?})",
                recovery.key, recovery.outcome, recovery.reason
            ));
            self.trace.record(
                "physics_recovery",
                self.load_generation,
                &serde_json::to_string(&recovery).unwrap_or_default(),
            );
        }
        let elapsed = started.elapsed().as_secs_f64() * 1000.0_f64;
        self.items
            .world
            .smooth_remote_visuals(self.game.delta_seconds());
        self.items.world.for_each_pose(|key, pose| {
            self.renderer.publish_physics_prop_pose(
                key,
                pose.position.to_array(),
                pose.rotation.to_array(),
            );
        });
        let stats = self.items.world.stats();
        if stats.auto_dropped_held.is_some() {
            self.game.release_gesture(GestureKind::Drop);
            Handling::Release.play(&mut self.audio.system, None);
            self.items.input.invalidate();
            self.items.target = None;
            self.items.release_blocked = false;
            self.observe_held_item();
            self.trace_world("item_auto_dropped");
        }
        if self.items.trace_bodies && self.trace.will_record("physics_frame") {
            self.trace.record("physics_frame", self.load_generation, &serde_json::json!({"frame": self.game.frame_count(), "held": self.items.world.held(), "stats": stats, "bodies": self.items.world.snapshots(), "contacts": self.items.world.contact_pairs(), "contact_impulses": self.items.world.contact_impulses()}).to_string());
        }
        if let Some(file) = self.items.log.as_mut()
            && writeln!(
                file,
                "{},{},{},{},{},{},{:.6},{:.6},{elapsed:.6},{:?},{}",
                self.game.frame_count(),
                stats.body_count,
                stats.dormant_bodies,
                stats.active_bodies,
                stats.sleeping_bodies,
                stats.substeps,
                stats.clamped_seconds,
                stats.step_millis,
                self.game.app_state(),
                self.console.is_open()
            )
            .is_err()
        {
            self.items.log = None;
        }
    }

    pub(crate) fn dispatch_item_interaction(&mut self) -> bool {
        if self.console.is_open()
            || self.game.app_state() != AppState::Playing
            || self.game.noclip_enabled()
        {
            return false;
        }
        self.items
            .world
            .sync_context(self.physical_player_context(), self.game.door_colliders());
        if let Some(InteractionTarget::RepairBoard(target)) = self.items.target {
            let repaired = self
                .game
                .repair_carried_board(&mut self.items.world, target.key);
            self.items.release_blocked = false;
            if repaired {
                self.game.repair_gesture(&target);
                Handling::Board.play(
                    &mut self.audio.system,
                    self.items.world.body_center(target.key),
                );
            }
            self.trace_world(if repaired {
                "board_repaired"
            } else {
                "board_repair_blocked"
            });
            return true;
        }
        if matches!(self.items.target, Some(InteractionTarget::Drop { key: _ })) {
            self.items.release_blocked = !self.game.drop_carried_item(&mut self.items.world);
            if !self.items.release_blocked {
                self.game.release_gesture(GestureKind::Drop);
                Handling::Release.play(&mut self.audio.system, None);
            }
            self.trace_world(if self.items.release_blocked {
                "item_drop_blocked"
            } else {
                "item_dropped"
            });
            return true;
        }
        if let Some(InteractionTarget::Activate { key, distance }) = self.items.target {
            let activated = self.items.world.activate(key);
            if activated {
                self.game.activate_gesture(distance);
                Handling::Touch.play(&mut self.audio.system, self.items.world.body_center(key));
            }
            self.trace_world(if activated {
                "item_activated"
            } else {
                "item_activation_blocked"
            });
            return true;
        }
        let eye = self.game.player_position;
        let view = self.game.view_direction();
        if let Some(InteractionTarget::Item { key, distance: _ }) = self.items.target {
            if self.shared_pickup(key) {
                return true;
            }
            let picked = self
                .items
                .world
                .pickup(key, eye, view, self.game.player_yaw);
            self.items.release_blocked = false;
            if picked {
                self.game.cancel_hand_gesture();
                self.play_item_sound(key);
            }
            self.trace_world(if picked {
                "item_picked_up"
            } else {
                "item_pickup_blocked"
            });
            return true;
        }
        false
    }
}

fn item_identity<'a>(
    key: u64,
    authored: &'a [(u64, String, String)],
    session: &'a crate::game::gameplay_runtime::Runtime,
) -> Option<(&'a str, &'a str)> {
    // Authored placements are installed in ascending key order. Removal
    // retains that ordering; session placements have their own identities.
    authored
        .binary_search_by_key(&key, |(body_key, _, _)| *body_key)
        .ok()
        .and_then(|index| authored.get(index))
        .map(|(_, instance, asset)| (instance.as_str(), asset.as_str()))
        .or_else(|| session.given_identity(key))
}

impl Items {
    pub(super) fn append_authoring_debug(
        &mut self,
        vertices: &mut Vec<crate::engine::render::Vertex>,
        game: &crate::game::Game,
        camera: &crate::engine::render::RenderCamera,
        drawable: crate::engine::render::DrawableSize,
    ) {
        let mut nearest = None;
        for body in self.world.physical_bodies() {
            let centre = body.centre;
            let offset = Vec3::new(
                centre.x - game.player_position.x,
                centre.y - game.player_position.y,
                centre.z - game.player_position.z,
            );
            if offset.length_squared() > 144.0 || offset.dot(game.view_direction()) < 0.0 {
                continue;
            }
            let rank = if body.held {
                0.0
            } else {
                offset.length_squared()
            };
            if nearest
                .as_ref()
                .is_none_or(|(previous, _)| rank < *previous)
            {
                nearest = Some((rank, body));
            }
        }
        let Some((_, body)) = nearest else {
            return;
        };
        let centre = body.centre;
        let Some((_, instance, asset)) = self.authored.iter().find(|(key, _, _)| *key == body.key)
        else {
            return;
        };
        let state = if body.held {
            "held"
        } else if self.world.body_is_dormant(body.key) {
            "dormant"
        } else if body.sleeping {
            "sleeping"
        } else {
            "awake"
        };
        super::world_labels::append_authoring_marker(
            vertices,
            &format!(
                "{instance}: {state} centre {:.3} {:.3} {:.3}",
                centre.x, centre.y, centre.z
            ),
            centre,
            camera,
            drawable,
        );
        let item = crate::engine::entities::volumes::TriggerItem {
            key: body.key,
            instance,
            asset,
            from: body.current,
            to: body.current,
            half_extents: body.half_extents,
            held: body.held,
            sleeping: body.sleeping,
            up_y: body.up_y,
            path: None,
            centre_path: Some(std::slice::from_ref(&centre)),
            path_times: None,
        };
        for (id, min, max, accepted) in game
            .entities()
            .developer_item_receipts(&item)
            .into_iter()
            .take(4)
        {
            super::world_labels::append_authoring_box(
                vertices, min, max, accepted, camera, drawable,
            );
            super::world_labels::append_authoring_marker(
                vertices,
                &format!(
                    "{id}: {}",
                    if accepted {
                        "eligible now"
                    } else {
                        "outside / filter / awake"
                    }
                ),
                Vec3::from_array(max),
                camera,
                drawable,
            );
        }
    }
    pub(super) fn release_hint(&self, developer_enabled: bool) -> Option<&'static str> {
        let _held_key = self.world.held()?;
        if self.release_blocked {
            Some("Make room to set this down.")
        } else if developer_enabled && self.world.held_movement_blocked() {
            Some("The item cannot follow here.")
        } else {
            None
        }
    }

    pub(super) fn append_release_hint(
        &mut self,
        vertices: &mut Vec<crate::engine::render::Vertex>,
        developer_enabled: bool,
    ) {
        if self.release_blocked && (self.world.held().is_none() || self.world.can_drop()) {
            self.release_blocked = false;
        }
        if let Some(hint) = self.release_hint(developer_enabled) {
            crate::game::ui::draw_text(vertices, hint, 24.0, 238.0, 0.75, [0.9, 0.75, 0.5]);
        }
    }
}
