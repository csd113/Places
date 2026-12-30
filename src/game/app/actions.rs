//! Explicit native acceptance actions, enqueued independently of the event loop.
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sdl3::event::Event;
use serde::Deserialize;

// Allows frame-spaced camera input for native demonstration recordings while
// retaining the 64 KiB file cap and the existing per-action validation.
const MAX_ACTIONS: usize = 512;
const MAX_SCRIPT_BYTES: u64 = 65_536;

// Serde generates empty field enums to reject unknown fields on empty action objects.
#[expect(
    clippy::empty_enums,
    reason = "Serde-generated field identifiers preserve strict empty action objects"
)]
mod wire {
    use super::AudioAction;
    use serde::Deserialize;

    #[derive(Clone, Debug, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    pub enum Action {
        Health {
            target: crate::engine::health::HealthTarget,
            change: crate::engine::health::HealthAction,
        },
        HealthRules {
            rules: crate::engine::health::HealthSettings,
        },
        Load {
            level: String,
        },
        Escape {},
        Audio(AudioAction),
        ConsoleEnabled {
            enabled: bool,
        },
        /// Fault injection through the real rollback/diagnostic path; no map bake.
        Ragdoll {
            id: String,
            enabled: bool,
        },
        Key {
            key: String,
            pressed: bool,
            #[serde(default)]
            repeat: bool,
        },
        Text {
            text: String,
            #[serde(default)]
            submit: bool,
        },
        Player {
            position: [f32; 3],
            yaw: f32,
            pitch: f32,
        },
        /// Camera orientation only, for native playthroughs using ordinary movement
        /// and interaction input without prescribing the player's position.
        View {
            yaw: f32,
            pitch: f32,
        },
        /// Aim from the actual eye at a world point without moving any actor.
        ViewAt {
            position: [f32; 3],
        },
        /// Gives an installed actor a diagnostic goal through its normal planner
        /// and collision-respecting mover; never changes its position.
        NavigationGoal {
            id: String,
            position: [f32; 3],
        },
        ItemPose {
            id: String,
            position: [f32; 3],
            rotation: [f32; 4],
        },
        ItemVelocity {
            id: String,
            linear: [f32; 3],
            angular: [f32; 3],
        },
        Fixture {
            id: String,
            on: bool,
        },
        /// Adjusts one installed source's focused-water contribution.
        CausticsSource {
            id: String,
            on: Option<bool>,
            intensity: Option<f32>,
            color: Option<[f32; 3]>,
        },
        /// Adjusts one installed water volume without rebuilding its geometry.
        CausticsWater {
            index: usize,
            tint: Option<[f32; 3]>,
            speed: Option<f32>,
            strength: Option<f32>,
        },
        AimItem {
            id: String,
        },
        /// A native acceptance camera action; it leaves the actor's pose and AI intact.
        AimEntity {
            id: String,
            #[serde(default)]
            yaw_offset_degrees: f32,
        },
        /// Direct authored-actor dispatch for explicit acceptance cases such as
        /// resetting a held group member. Normal gameplay continues to use Interact.
        Activate {
            id: String,
        },
        Mouse {
            button: String,
            pressed: bool,
            #[serde(default)]
            recapture: bool,
        },
        /// Resource/ownership witness without GPU readback. Its named anchor can
        /// sequence long developer campaigns within the existing per-step bounds.
        Checkpoint {
            name: String,
        },
        /// Explicit native acceptance through the ordinary save/resume paths.
        SaveCheckpoint {
            name: String,
        },
        ResumeCheckpoint {},
        Capture {
            name: String,
        },
        Resize {
            width: u32,
            height: u32,
        },
        Quality {
            level: String,
        },
        Lighting {
            quality: String,
        },
        LowLighting {
            enabled: bool,
        },
        Focus {
            focused: bool,
        },
        Quit {},
    }
}

pub use wire::Action;

impl Action {
    /// Accept UI input in a round, but never a developer teleport, extra
    /// viewpoint, item override, or map-specific gameplay command.
    pub(super) const fn available_during_round(&self) -> bool {
        matches!(
            self,
            Self::Key {
                key: _,
                pressed: _,
                repeat: _
            } | Self::Escape {}
                | Self::Text { text: _, submit: _ }
                | Self::Capture { name: _ }
                | Self::Checkpoint { name: _ }
                | Self::Resize {
                    width: _,
                    height: _
                }
                | Self::Focus { focused: _ }
                | Self::Audio(_)
                | Self::Quit {}
        )
    }
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    /// "start" or a request/upload/ready/failed level anchor; first occurrence.
    after: String,
    delay_ms: u64,
    action: Action,
}

fn validate_pose_action(action: &Action) -> Result<(), String> {
    validate_caustics_action(action)?;
    validate_audio_action(action)?;
    if let Action::View { yaw, pitch } = action
        && (!yaw.is_finite() || !pitch.is_finite() || pitch.abs() > 85.0)
    {
        return Err("Native view requires finite angles and pitch within 85 degrees".into());
    }
    if let Action::ViewAt { position } = action
        && position
            .iter()
            .any(|value| !value.is_finite() || value.abs() > 100_000.0)
    {
        return Err("Native view target requires finite bounded coordinates".into());
    }
    if let Action::NavigationGoal { id, position } = action
        && (id.is_empty()
            || id.len() > 256
            || position
                .iter()
                .any(|value| !value.is_finite() || value.abs() > 100_000.0))
    {
        return Err("Native navigation goal requires a bounded id and finite coordinates".into());
    }
    if let Action::AimEntity {
        id,
        yaw_offset_degrees,
    } = action
        && (id.is_empty()
            || id.len() > 256
            || !yaw_offset_degrees.is_finite()
            || yaw_offset_degrees.abs() > 180.0)
    {
        return Err(
            "Native actor aim requires a bounded id and finite yaw offset within 180 degrees"
                .to_string(),
        );
    }
    if let Action::ItemVelocity {
        id,
        linear,
        angular,
    } = action
        && (id.is_empty()
            || id.len() > 256
            || linear
                .iter()
                .chain(angular.iter())
                .any(|value| !value.is_finite())
            || glam::Vec3::from_array(*linear).length() > 20.0
            || glam::Vec3::from_array(*angular).length() > 20.0)
    {
        return Err(
            "Native item velocity requires an id and finite magnitudes at most 20".to_string(),
        );
    }
    if let Action::Fixture { id, on: _ }
    | Action::AimItem { id }
    | Action::Activate { id }
    | Action::Ragdoll { id, enabled: _ } = action
        && (id.is_empty() || id.len() > 256)
    {
        return Err("Native fixture requires a bounded id".to_string());
    }
    if let Action::Player {
        position,
        yaw,
        pitch,
    } = action
        && (position
            .iter()
            .any(|value| !value.is_finite() || value.abs() > 100_000.0)
            || !yaw.is_finite()
            || !pitch.is_finite()
            || pitch.abs() > 85.0)
    {
        return Err(
            "Native player pose must have finite bounded coordinates and pitch".to_string(),
        );
    }
    if let Action::ItemPose {
        id,
        position,
        rotation,
    } = action
        && (id.is_empty()
            || id.len() > 256
            || position
                .iter()
                .any(|value| !value.is_finite() || value.abs() > 100_000.0)
            || rotation.iter().any(|value| !value.is_finite())
            || (glam::Quat::from_array(*rotation).length_squared() - 1.0).abs() > 0.001)
    {
        return Err(
            "Native item pose requires an authored id, bounded position and unit quaternion"
                .to_string(),
        );
    }
    Ok(())
}

fn validate_caustics_action(action: &Action) -> Result<(), String> {
    let (color, intensity, speed, maximum) = if let Action::CausticsSource {
        id,
        on,
        intensity,
        color,
    } = action
    {
        if id.is_empty()
            || id.len() > 256
            || (on.is_none() && intensity.is_none() && color.is_none())
        {
            return Err("Native caustics source requires a bounded id and a change".to_string());
        }
        (color.as_ref(), *intensity, None, 8.0)
    } else if let Action::CausticsWater {
        index,
        tint,
        speed,
        strength,
    } = action
    {
        if *index >= 8000 || (tint.is_none() && speed.is_none() && strength.is_none()) {
            return Err("Native caustics water requires a bounded index and a change".to_string());
        }
        (tint.as_ref(), *strength, *speed, 1.0)
    } else {
        return Ok(());
    };
    if color.is_some_and(|channels| {
        channels
            .iter()
            .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
    }) || intensity.is_some_and(|value| !value.is_finite() || !(0.0..=maximum).contains(&value))
        || speed.is_some_and(|value| !value.is_finite() || !(0.0..=8.0).contains(&value))
    {
        return Err(
            "Native caustics requires colour/strength in 0..1 and intensity/speed in 0..8"
                .to_string(),
        );
    }
    Ok(())
}

fn valid_anchor(anchor: &str) -> bool {
    anchor == "start"
        || anchor
            .strip_prefix("checkpoint:")
            .is_some_and(valid_capture_name)
        || ["request:", "upload:", "ready:", "failed:"]
            .iter()
            .any(|prefix| {
                anchor
                    .strip_prefix(prefix)
                    .is_some_and(|id| !id.is_empty() && id.len() <= 256)
            })
}

fn parse(bytes: &[u8]) -> Result<Vec<Step>, String> {
    let steps: Vec<Step> = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    if steps.is_empty() || steps.len() > MAX_ACTIONS {
        return Err(format!(
            "Native action script must contain 1..{MAX_ACTIONS} actions"
        ));
    }
    for step in &steps {
        if !valid_anchor(&step.after) || step.delay_ms > 60_000 {
            return Err("Invalid action anchor or delay (maximum 60000 ms)".to_string());
        }
        validate_pose_action(&step.action)?;
        validate_action(&step.action)?;
    }
    Ok(steps)
}

fn validate_key_action(action: &Action) -> Result<(), String> {
    if let Action::Key {
        key,
        pressed: _,
        repeat: _,
    } = action
        && sdl3::keyboard::Keycode::from_name(key).is_none()
    {
        return Err("Unknown SDL key name".to_string());
    }
    Ok(())
}

fn valid_capture_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
}

fn validate_evidence_action(action: &Action) -> Result<(), String> {
    if let Action::Capture { name } | Action::Checkpoint { name } | Action::SaveCheckpoint { name } =
        action
        && !valid_capture_name(name)
    {
        return Err("Capture and checkpoint names must be short filename stems".into());
    }
    Ok(())
}

fn validate_health_action(action: &Action) -> Result<(), String> {
    if let Action::Health { target: _, change } = action {
        change.validate().map_err(|problem| problem.to_string())?;
    }
    if let Action::HealthRules { rules } = action {
        rules.validate().map_err(|problem| problem.to_string())?;
    }
    Ok(())
}

fn validate_action_inputs(action: &Action) -> Result<(), String> {
    validate_health_action(action)?;
    validate_key_action(action)?;
    validate_evidence_action(action)
}

fn validate_window_size(width: u32, height: u32) -> Result<(), String> {
    if !(64..=8192).contains(&width) || !(64..=8192).contains(&height) {
        return Err("Native test window dimensions must be 64..8192".to_string());
    }
    Ok(())
}

fn validate_action(action: &Action) -> Result<(), String> {
    validate_action_inputs(action)?;
    match action {
        Action::Load { level } if level.is_empty() || level.len() > 256 => {
            return Err("Invalid requested level id".to_string());
        }
        Action::Resize { width, height } => validate_window_size(*width, *height)?,
        Action::Quality { level }
            if crate::engine::quality::QualityLevel::parse(level).is_none() =>
        {
            return Err("Invalid quality".to_string());
        }
        Action::Lighting { quality }
            if crate::engine::quality::QualityLevel::parse(quality).is_none() =>
        {
            return Err("Invalid lighting quality".to_string());
        }
        Action::Text { text, submit: _ } if text.len() > 256 || !text.is_ascii() => {
            return Err("Native text input must be at most 256 ASCII bytes".to_string());
        }
        Action::Mouse {
            button,
            pressed: _,
            recapture: _,
        } if button != "left" => {
            return Err("Native item mouse action supports the left button".to_string());
        }
        Action::Health {
            target: _,
            change: _,
        }
        | Action::HealthRules { rules: _ }
        | Action::ConsoleEnabled { enabled: _ }
        | Action::Key {
            key: _,
            pressed: _,
            repeat: _,
        }
        | Action::Text { text: _, submit: _ }
        | Action::Player {
            position: _,
            yaw: _,
            pitch: _,
        }
        | Action::View { yaw: _, pitch: _ }
        | Action::ViewAt { position: _ }
        | Action::NavigationGoal { id: _, position: _ }
        | Action::ItemPose {
            id: _,
            position: _,
            rotation: _,
        }
        | Action::ItemVelocity {
            id: _,
            linear: _,
            angular: _,
        }
        | Action::Fixture { id: _, on: _ }
        | Action::CausticsSource {
            id: _,
            on: _,
            intensity: _,
            color: _,
        }
        | Action::CausticsWater {
            index: _,
            tint: _,
            speed: _,
            strength: _,
        }
        | Action::AimItem { id: _ }
        | Action::AimEntity {
            id: _,
            yaw_offset_degrees: _,
        }
        | Action::Activate { id: _ }
        | Action::Mouse {
            button: _,
            pressed: _,
            recapture: _,
        }
        | Action::Capture { name: _ }
        | Action::Checkpoint { name: _ }
        | Action::SaveCheckpoint { name: _ }
        | Action::ResumeCheckpoint {}
        | Action::Load { level: _ }
        | Action::Audio(_)
        | Action::Escape {}
        | Action::Quit {}
        | Action::Quality { level: _ }
        | Action::Lighting { quality: _ }
        | Action::LowLighting { enabled: _ }
        | Action::Focus { focused: _ }
        | Action::Ragdoll { id: _, enabled: _ } => {}
    }
    Ok(())
}

struct Slot {
    step: Step,
    enqueued: OnceLock<Instant>,
    handled: AtomicBool,
}

pub struct Received {
    pub id: usize,
    pub action: Action,
    pub latency: Duration,
}

pub struct Actions {
    event_type: u32,
    slots: Arc<Vec<Slot>>,
    anchors: Option<mpsc::SyncSender<(String, Instant)>>,
    handle: Option<JoinHandle<Result<(), String>>>,
    stop: Arc<AtomicBool>,
}
impl Actions {
    /// Inert unless `PLACES_BENCH_ACTIONS` names a script and `PLACES_BENCH=1`.
    pub fn from_env(events: &sdl3::EventSubsystem, window_id: u32) -> Result<Option<Self>, String> {
        let Some(path) = std::env::var_os("PLACES_BENCH_ACTIONS") else {
            return Ok(None);
        };
        if std::env::var("PLACES_BENCH").as_deref() != Ok("1") {
            return Err("PLACES_BENCH_ACTIONS requires PLACES_BENCH=1".to_string());
        }
        let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
        let mut bytes = Vec::new();
        let _take_status = file
            .take(MAX_SCRIPT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SCRIPT_BYTES {
            return Err("Native action script exceeds 64 KiB".to_string());
        }
        let steps = parse(&bytes)?;
        // SAFETY: this id is used exclusively for null-pointer User events.
        // The integer code indexes owned slots; neither native pointer is dereferenced.
        let event_type = unsafe { events.register_event() }.map_err(|error| error.to_string())?;
        let slots = Arc::new(
            steps
                .into_iter()
                .map(|step| Slot {
                    step,
                    enqueued: OnceLock::new(),
                    handled: AtomicBool::new(false),
                })
                .collect::<Vec<_>>(),
        );
        let worker_slots = Arc::clone(&slots);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let (anchors, notifications) = mpsc::sync_channel(MAX_ACTIONS);
        let sender = events.event_sender();
        let handle = std::thread::Builder::new()
            .name("places-native-actions".to_string())
            .spawn(move || {
                let mut times = HashMap::from([("start".to_string(), Instant::now())]);
                loop {
                    if worker_stop.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    let mut wait = Duration::from_millis(20);
                    let mut unfinished = false;
                    for (id, slot) in worker_slots.iter().enumerate() {
                        if slot.enqueued.get().is_some() {
                            continue;
                        }
                        unfinished = true;
                        let Some(anchor) = times.get(&slot.step.after) else {
                            continue;
                        };
                        let deadline = anchor
                            .checked_add(Duration::from_millis(slot.step.delay_ms))
                            .ok_or_else(|| "Action deadline overflow".to_string())?;
                        let now = Instant::now();
                        if now < deadline {
                            wait = wait.min(deadline.saturating_duration_since(now));
                            continue;
                        }
                        slot.enqueued.set(now).map_err(|existing| {
                            format!("Action {id} was already enqueued at {existing:?}")
                        })?;
                        sender
                            .push_event(Event::User {
                                timestamp: 0,
                                window_id,
                                type_: event_type,
                                code: i32::try_from(id).map_err(|error| error.to_string())?,
                                data1: std::ptr::null_mut(),
                                data2: std::ptr::null_mut(),
                            })
                            .map_err(|error| error.to_string())?;
                    }
                    if !unfinished {
                        return Ok(());
                    }
                    match notifications.recv_timeout(wait) {
                        Ok((key, time)) => {
                            let _configured_entry = times.entry(key).or_insert(time);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Some(Self {
            event_type,
            slots,
            anchors: Some(anchors),
            handle: Some(handle),
            stop,
        }))
    }

    /// The main loop publishes only lifecycle anchors used by this script.
    pub fn notify(&self, anchor: &str) -> Result<(), String> {
        if !self.slots.iter().any(|slot| slot.step.after == anchor) {
            return Ok(());
        }
        if let Some(sender) = &self.anchors {
            match sender.try_send((anchor.to_string(), Instant::now())) {
                Ok(()) | Err(mpsc::TrySendError::Disconnected(_)) => {}
                Err(mpsc::TrySendError::Full(_)) => {
                    return Err("Native action notification queue full".to_string());
                }
            }
        }
        Ok(())
    }

    pub const fn owns_event(&self, event: &Event) -> bool {
        if let Event::User {
            type_,
            timestamp: _,
            window_id: _,
            code: _,
            data1: _,
            data2: _,
        } = event
        {
            *type_ == self.event_type
        } else {
            false
        }
    }

    /// Only window controls run before data preparation; other bounded script
    /// slots remain unacknowledged until the ordinary frame loop handles them.
    pub fn receive_bootstrap(&self, event: &Event) -> Option<Received> {
        let Event::User {
            type_,
            code,
            timestamp: _,
            window_id: _,
            data1: _,
            data2: _,
        } = event
        else {
            return None;
        };
        if *type_ != self.event_type {
            return None;
        }
        let slot = self.slots.get(usize::try_from(*code).ok()?)?;
        if matches!(
            slot.step.action,
            Action::Quit {}
                | Action::Resize {
                    width: _,
                    height: _
                }
        ) {
            self.receive(event)
        } else {
            None
        }
    }

    /// Call from `handle_event`, before ordinary gameplay/menu event handling.
    pub fn receive(&self, event: &Event) -> Option<Received> {
        let Event::User {
            type_,
            code,
            timestamp: _,
            window_id: _,
            data1: _,
            data2: _,
        } = event
        else {
            return None;
        };
        if *type_ != self.event_type {
            return None;
        }
        let id = usize::try_from(*code).ok()?;
        let slot = self.slots.get(id)?;
        let enqueued = slot.enqueued.get()?;
        if slot.handled.swap(true, Ordering::Relaxed) {
            return None;
        }
        Some(Received {
            id,
            action: slot.step.action.clone(),
            latency: enqueued.elapsed(),
        })
    }

    /// Bench/capture limits must not terminate before all scripted events are handled.
    pub fn complete(&self) -> bool {
        self.slots
            .iter()
            .all(|slot| slot.handled.load(Ordering::Relaxed))
    }
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.anchors = None;
    }
    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub fn join_finished(&mut self) -> Result<bool, String> {
        if !self.is_finished() {
            return Ok(false);
        }
        if let Some(handle) = self.handle.take() {
            handle.join().map_err(|payload| {
                format!(
                    "Native action injector panicked: {}",
                    crate::engine::logging::panic_message(payload.as_ref())
                )
            })??;
        }
        Ok(true)
    }
}
impl Drop for Actions {
    fn drop(&mut self) {
        self.shutdown();
        if let Err(error) = self.join_finished() {
            crate::engine::logging::warn(format!("[actions] shutdown: {error}"));
        }
    }
}

impl crate::game::app::FrameLoop<'_> {
    pub fn set_scripted_console(&mut self, enabled: bool) {
        self.settings.developer_console = enabled;
        self.reconcile_console();
        self.sync_mouse_capture();
    }

    pub(super) fn scripted_checkpoint(&mut self, name: &str) {
        let anchor = format!("checkpoint:{name}");
        self.record_world_snapshot(&anchor);
        if let Some(actions) = &self.actions
            && let Err(error) = actions.notify(&anchor)
        {
            self.fatal_error = Some(error);
            self.game.stop();
        }
    }

    pub(super) fn scripted_quit(&mut self) -> bool {
        if !self.items.captures.is_empty() {
            self.items.quit_after_captures = true;
            return true;
        }
        self.handle_event(&Event::Quit { timestamp: 0 })
    }
    pub fn resize_scripted_window(&mut self, width: u32, height: u32) {
        if let Err(error) = self.window.set_size(width, height) {
            self.fatal_error = Some(error.to_string());
            self.game.stop();
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioAction {
    pub headphones: bool,
    pub muted: bool,
    pub master: f32,
}
fn validate_audio_action(action: &Action) -> Result<(), String> {
    if let Action::Audio(change) = action
        && (!change.master.is_finite() || !(0.0..=1.0).contains(&change.master))
    {
        return Err("Native audio master must be finite in 0..1".into());
    }
    Ok(())
}
