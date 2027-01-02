//! Bindable actions, key reservation and deterministic conflict handling.

use crate::engine::input::canonical_key_name;
use serde::{Deserialize, Serialize};

pub(in crate::game) const CHAT_KEY: sdl3::keyboard::Keycode = sdl3::keyboard::Keycode::T;

/// Keys the shell owns and an action may never bind.
///
/// `ESC` opens the pause menu and cancels a rebind; `-` / keypad `-` toggles
/// the performance overlay; F8 selects diagnostic views in diagnostic builds.
/// Accepting one of these as a binding would create conflicting owners, so the
/// rebind is rejected with a message instead.
pub const RESERVED_KEYS: [&str; 5] = ["ESC", "-", "KEYPAD -", "F8", "F1"];

/// True when `name` (as produced by [`crate::game::input::keycode_to_str`]) is
/// reserved by the shell.
#[must_use]
pub fn is_reserved_key(name: &str) -> bool {
    canonical_key_name(name).is_some_and(|normalized| RESERVED_KEYS.contains(&normalized.as_str()))
}

fn wave_uses_chat_key(action: &str, key: &str) -> bool {
    action == "wave" && CHAT_KEY.name().eq_ignore_ascii_case(key)
}

/// Player-facing label of a bindable action (`strafe_right` → `Strafe Right`).
///
/// The settings screen shows this instead of the internal `snake_case` name in
/// its prompts and status messages.
#[must_use]
pub fn action_label(action: &str) -> String {
    action
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().collect::<String>() + chars.as_str()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Player-rebindable gameplay key bindings.
///
/// The defaults are the conventional desktop layout: `W`/`A`/`S`/`D` for
/// movement, the arrow keys for looking, `SPACE` to jump (and swim up), `C` to
/// crouch, `E` to interact, `F` to toggle the flashlight and `K` to wave.
/// Each action can be rebound in Settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct KeyBindings {
    pub forward: String,
    pub backward: String,
    pub strafe_left: String,
    pub strafe_right: String,
    pub look_up: String,
    pub look_down: String,
    pub look_left: String,
    pub look_right: String,
    /// Jump, and swim upwards while in deep water.
    ///
    /// Added after the first release: a saved file without this key gets the
    /// default rather than invalidating the whole file.
    #[serde(default = "default_jump_binding")]
    pub jump: String,
    /// Toggle crouching (a press toggles the stance; holding does not repeat).
    ///
    /// Added after the first release, like `jump`: a saved file without this
    /// key gets the `C` default.
    #[serde(default = "default_crouch_binding")]
    pub crouch: String,
    /// Interact with the object in reach (press once; holding does not
    /// repeat).
    ///
    /// Added after the first release, like `jump` and `crouch`: a saved file
    /// without this key gets the `E` default without rewriting any binding the
    /// player customized.
    #[serde(default = "default_interact_binding")]
    pub interact: String,
    /// Toggle the handheld flashlight once per press.
    ///
    /// Older saved files receive `F`; if another action already uses that key,
    /// sanitization preserves it and leaves Flashlight unbound for the player
    /// to choose a free key in Controls.
    #[serde(default = "default_flashlight_binding")]
    pub flashlight: String,
    /// Open or close the opt-in developer console. Defaults to backtick.
    pub console: String,
    /// Play the player mannequin's wave once per press.
    pub wave: String,
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            forward: "W".to_string(),
            backward: "S".to_string(),
            strafe_left: "A".to_string(),
            strafe_right: "D".to_string(),
            look_up: "UP".to_string(),
            look_down: "DOWN".to_string(),
            look_left: "LEFT".to_string(),
            look_right: "RIGHT".to_string(),
            jump: default_jump_binding(),
            crouch: default_crouch_binding(),
            interact: default_interact_binding(),
            flashlight: default_flashlight_binding(),
            console: "`".to_string(),
            wave: "K".to_string(),
        }
    }
}

/// The default jump binding. `SPACE` is not a menu navigation key, so it can
/// stay a gameplay binding in every screen.
fn default_jump_binding() -> String {
    "SPACE".to_string()
}

/// The default crouch binding: `C` is beside the WASD movement keys and is not
/// a menu navigation key or a reserved shell key.
fn default_crouch_binding() -> String {
    "C".to_string()
}

/// The default interact binding: `E` is beside the WASD movement keys and is
/// not a menu navigation key or a reserved shell key. A settings file written
/// before Interact existed has no `interact` key, so serde supplies this
/// default without touching any customized binding; if `E` is already taken by
/// a customized binding, [`KeyBindings::sanitize`] leaves Interact unbound
/// rather than overwriting the player's choice.
fn default_interact_binding() -> String {
    "E".to_string()
}

/// The default flashlight binding: `F` is near the movement keys and is not a
/// menu navigation key or a reserved shell key.
fn default_flashlight_binding() -> String {
    "F".to_string()
}

impl KeyBindings {
    /// Returns the assigned key for a given action name.
    #[must_use]
    pub fn get_key(&self, action: &str) -> Option<&str> {
        match action {
            "forward" => Some(&self.forward),
            "backward" => Some(&self.backward),
            "strafe_left" => Some(&self.strafe_left),
            "strafe_right" => Some(&self.strafe_right),
            "look_up" => Some(&self.look_up),
            "look_down" => Some(&self.look_down),
            "look_left" => Some(&self.look_left),
            "look_right" => Some(&self.look_right),
            "jump" => Some(&self.jump),
            "crouch" => Some(&self.crouch),
            "interact" => Some(&self.interact),
            "flashlight" => Some(&self.flashlight),
            "console" => Some(&self.console),
            "wave" => Some(&self.wave),
            _ => None,
        }
    }

    /// Checks if a proposed key is already bound to another action.
    /// Returns `Some(conflicting_action_name)` if a conflict is detected.
    #[must_use]
    pub fn check_conflict(&self, target_action: &str, new_key: &str) -> Option<&'static str> {
        let normalized = canonical_key_name(new_key)?;
        Self::ACTIONS.into_iter().find(|action| {
            *action != target_action
                && self
                    .get_key(action)
                    .and_then(canonical_key_name)
                    .is_some_and(|key| key == normalized)
        })
    }

    /// Every bindable action, in settings-screen order.
    pub const ACTIONS: [&'static str; 14] = [
        "forward",
        "strafe_left",
        "strafe_right",
        "backward",
        "look_up",
        "look_down",
        "look_left",
        "look_right",
        "jump",
        "crouch",
        "interact",
        "flashlight",
        "console",
        "wave",
    ];

    /// Rebinds an action to a new key if there is no conflict.
    /// # Errors
    ///
    /// Returns a message when `action` is not a known binding name, `new_key`
    /// is reserved by the shell, or `new_key` is already bound to another
    /// action.
    pub fn set_key(&mut self, action: &str, new_key: &str) -> Result<(), String> {
        if self.get_key(action).is_none() {
            return Err(format!("Unknown action: {action}"));
        }
        let Some(key) = canonical_key_name(new_key) else {
            return Err(format!("Unknown key: {}", new_key.trim()));
        };
        if is_reserved_key(&key) {
            return Err(format!(
                "Key '{key}' is reserved for pause/help/overlay/diagnostics"
            ));
        }
        if wave_uses_chat_key(action, &key) {
            return Err(format!("Key '{key}' opens multiplayer chat"));
        }
        if let Some(conflicting) = self.check_conflict(action, &key) {
            return Err(format!(
                "Key '{}' is already bound to '{}'",
                new_key.trim(),
                action_label(conflicting)
            ));
        }
        self.assign(action, &key)
    }

    /// Assigns a binding without conflict or reservation checks.
    ///
    /// Only [`Self::set_key`] (which validates first) and
    /// [`Self::sanitize`] (which repairs a hand-edited file) may call this.
    fn assign(&mut self, action: &str, new_key: &str) -> Result<(), String> {
        let key = new_key.trim().to_uppercase();
        match action {
            "forward" => self.forward = key,
            "backward" => self.backward = key,
            "strafe_left" => self.strafe_left = key,
            "strafe_right" => self.strafe_right = key,
            "look_up" => self.look_up = key,
            "look_down" => self.look_down = key,
            "look_left" => self.look_left = key,
            "look_right" => self.look_right = key,
            "jump" => self.jump = key,
            "crouch" => self.crouch = key,
            "interact" => self.interact = key,
            "flashlight" => self.flashlight = key,
            "console" => self.console = key,
            "wave" => self.wave = key,
            _ => return Err(format!("Unknown action: {action}")),
        }
        Ok(())
    }

    /// Repairs a binding set that could not come from the settings screen.
    ///
    /// A hand-edited or corrupted `settings.json` can contain an unknown name,
    /// a reserved key or two actions sharing one key. Valid keys are reserved
    /// first, then each bad entry falls back to its default in a fixed order.
    /// Empty names remain unbound across reloads. When an action's
    /// default is itself already taken — an old file that customized `jump` to
    /// `E` before Interact existed, for example — the action is left unbound
    /// rather than overwriting the existing binding or leaving a duplicate the
    /// input lookup would silently shadow; the player can rebind it in
    /// Controls.
    pub fn sanitize(&mut self) {
        let defaults = Self::default();
        let mut used: Vec<String> = Vec::new();
        let mut repair = Vec::new();
        // Reserve valid authored keys before filling defaults. An invalid
        // early action must not steal a later action's valid custom binding.
        for action in Self::ACTIONS {
            let current = self.get_key(action).map_or("", str::trim);
            let key = if current.is_empty() {
                // Empty is the persisted representation of an unbound action.
                String::new()
            } else if let Some(key) = canonical_key_name(current)
                && !is_reserved_key(&key)
                && !wave_uses_chat_key(action, &key)
                && !used.contains(&key)
            {
                used.push(key.clone());
                key
            } else {
                repair.push(action);
                String::new()
            };
            self.assign_sanitized(action, &key);
        }
        for action in repair {
            let fallback = defaults.get_key(action).unwrap_or("");
            if !used.iter().any(|key| key == fallback) {
                self.assign_sanitized(action, fallback);
                used.push(fallback.to_string());
            }
        }
    }

    fn assign_sanitized(&mut self, action: &str, key: &str) {
        if let Err(error) = self.assign(action, key) {
            crate::engine::logging::warn(format!("[settings] could not sanitize binding: {error}"));
        }
    }
}

use sdl3::keyboard::Keycode;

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
