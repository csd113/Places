//! Small, named forms expose existing engine capabilities without raw JSON panels.

use crate::editor::document::components::{Capability as C, Field as F, Kind as K, Target as T};

pub(super) fn identity() -> Vec<F> {
    vec![
        F::new(T::Identity, "id", "Stable identity", K::Text, "\"\""),
        F::new(T::Object, "display_name", "Display name", K::Text, "\"\""),
        F::new(
            T::Component("interactable"),
            "prompt",
            "Interaction prompt",
            K::Text,
            "\"Interact\"",
        ),
        F::new(
            T::Component("interactable"),
            "label",
            "World label",
            K::Text,
            "\"\"",
        ),
        F::new(
            T::Component("interactable"),
            "enabled",
            "Interaction enabled",
            K::Bool,
            "true",
        ),
        F::new(
            T::Component("interactable"),
            "reach",
            "Interaction reach m",
            K::Number,
            "2.5",
        ),
    ]
}
pub(super) fn lighting(fixture: Option<&crate::engine::level::LightFixtureDef>) -> Vec<F> {
    if let Some(light) = fixture {
        let mut list = vec![
            F::new(T::Object, "switch_group", "Shared circuit", K::Text, "\"\""),
            falloff(T::Object),
            F::new(
                T::Object,
                "ultraviolet",
                "Ultraviolet (0 to 8)",
                K::Number,
                "0.0",
            ),
        ];
        if light.supports_caustics() {
            list.push(F::new(
                T::Object,
                "caustics",
                "Water caustics",
                K::Bool,
                "true",
            ));
        }
        return list;
    }
    vec![
        F::new(T::Object, "switch_group", "Shared circuit", K::Text, "\"\""),
        F::new(
            T::Component("light"),
            "enabled",
            "Light enabled",
            K::Bool,
            "true",
        ),
        F::new(
            T::Component("light"),
            "switchable",
            "Switchable",
            K::Bool,
            "false",
        ),
        F::new(
            T::Component("light"),
            "emission_scale",
            "Emission scale",
            K::Number,
            "1.0",
        ),
    ]
}
pub(super) fn carry() -> Vec<F> {
    vec![
        F::new(
            T::Component("carry"),
            "item",
            "Requested item identity",
            K::Text,
            "\"\"",
        ),
        F::new(
            T::Component("carry"),
            "socket",
            "Animated hand node",
            K::Text,
            "\"hand.R\"",
        ),
        F::new(
            T::Component("carry"),
            "offset",
            "Hand local offset metres",
            K::Vector,
            "[0,0,0]",
        ),
        F::new(
            T::Component("carry"),
            "rotation_degrees",
            "Hand local XYZ degrees",
            K::Vector,
            "[0,0,0]",
        ),
        F::new(
            T::Component("carry"),
            "idle_clip",
            "Carry idle clip",
            K::Text,
            "\"carry_idle\"",
        ),
        F::new(
            T::Component("carry"),
            "walk_clip",
            "Carry walk clip",
            K::Text,
            "\"carry_walk\"",
        ),
    ]
}

pub(super) fn physics() -> Vec<F> {
    vec![
        F::new(T::Physics, "reset_group", "Reset group", K::Text, "\"\""),
        F::new(
            T::Object,
            "size",
            "Fixed collision [W,H,D]",
            K::Vector,
            "[0.6,0.9,0.6]",
        ),
        F::new(T::Physics, "friction", "Friction", K::Number, "0.6"),
        F::new(T::Physics, "restitution", "Bounce", K::Number, "0.05"),
        F::new(
            T::Physics,
            "linear_damping",
            "Linear damping",
            K::Number,
            "0.1",
        ),
        F::new(
            T::Physics,
            "angular_damping",
            "Angular damping",
            K::Number,
            "0.2",
        ),
    ]
}
pub(super) fn ai() -> Vec<F> {
    let mut fields = vec![
        F::new(
            T::Component("ai"),
            "behavior",
            "Behavior",
            K::Choice(&[
                "idler", "wanderer", "skittish", "prey", "predator", "follower",
            ]),
            "\"idler\"",
        ),
        F::new(
            T::Component("ai"),
            "idle_clip",
            "Idle clip",
            K::Text,
            "null",
        ),
        F::new(
            T::Component("ai"),
            "move_clip",
            "Moving clip",
            K::Text,
            "null",
        ),
        F::new(T::Component("ai"), "role", "Role tag", K::Text, "null"),
        F::new(
            T::Component("ai"),
            "receive_alerts",
            "Receive alerts",
            K::Bool,
            "false",
        ),
        F::new(
            T::Component("ai"),
            "sight_fov_degrees",
            "Field of view (degrees)",
            K::Number,
            "200",
        ),
        F::new(
            T::Component("ai"),
            "flee_distance",
            "Flee distance (m)",
            K::Number,
            "5",
        ),
        F::new(
            T::Component("ai"),
            "pursue_distance",
            "Pursue distance (m)",
            K::Number,
            "12",
        ),
        F::new(
            T::Component("ai"),
            "wander_radius",
            "Wander radius (m)",
            K::Number,
            "4",
        ),
        F::new(
            T::Component("ai"),
            "idle_seconds",
            "Idle duration (s)",
            K::Number,
            "2.5",
        ),
        F::new(
            T::Component("ai"),
            "hide_seconds",
            "Hide duration (s)",
            K::Number,
            "8",
        ),
    ];
    fields.extend(movement_and_light());
    fields.extend(nav_body());
    fields
}

fn movement_and_light() -> Vec<F> {
    vec![
        F::new(
            T::Component("ai"),
            "walk_speed",
            "Walk m/s",
            K::Number,
            "1.0",
        ),
        F::new(T::Component("ai"), "run_speed", "Run m/s", K::Number, "2.0"),
        F::new(
            T::Component("ai"),
            "search_after_seconds",
            "Predator search delay s",
            K::Number,
            "8.0",
        ),
        F::new(
            T::Component("ai"),
            "search_radius",
            "Predator search radius m",
            K::Number,
            "12.0",
        ),
        F::new(
            T::Component("ai"),
            "sight_range",
            "Sight range m",
            K::Number,
            "8.0",
        ),
        F::new(
            T::Component("ai"),
            "catch_radius",
            "Catch radius m",
            K::Number,
            "0.45",
        ),
        F::new(
            T::Component("ai"),
            "catch_height",
            "Catch height m",
            K::Number,
            "0.8",
        ),
        F::new(
            T::Component("ai"),
            "hearing_range",
            "Hearing range m",
            K::Number,
            "6.0",
        ),
        F::new(
            T::Component("ai"),
            "can_open_doors",
            "AI may open doors",
            K::Bool,
            "false",
        ),
        F::new(
            T::Component("light_response"),
            "reveal_only",
            "Visible only in beam",
            K::Bool,
            "false",
        ),
        F::new(
            T::Component("light_response"),
            "enter_intensity",
            "Beam enter intensity",
            K::Number,
            "0.035",
        ),
        F::new(
            T::Component("light_response"),
            "exit_intensity",
            "Beam exit intensity",
            K::Number,
            "0.005",
        ),
        F::new(
            T::Component("light_response"),
            "release_seconds",
            "Beam release seconds",
            K::Number,
            "0.2",
        ),
    ]
}
fn nav_body() -> Vec<F> {
    vec![
        F::new(
            T::Component("nav_agent"),
            "speed_mps",
            "Navigation speed m/s",
            K::Number,
            "1.2",
        ),
        F::new(
            T::Component("nav_agent"),
            "radius",
            "Body radius m",
            K::Number,
            "0.3",
        ),
        F::new(
            T::Component("nav_agent"),
            "height",
            "Body height m",
            K::Number,
            "1.8",
        ),
        F::new(
            T::Component("nav_agent"),
            "step_height",
            "Step height m",
            K::Number,
            "0.4",
        ),
        F::new(
            T::Component("nav_agent"),
            "max_slope",
            "Maximum walk slope",
            K::Number,
            "2.6666667",
        ),
    ]
}

pub(super) fn audio() -> Vec<F> {
    vec![
        F::new(
            T::Component("audio"),
            "time_domain",
            "Clock",
            K::Choice(&["world", "real"]),
            "\"world\"",
        ),
        F::new(
            T::Component("audio"),
            "sound",
            "Installed sound cue",
            K::Text,
            "\"switch_click\"",
        ),
        F::new(T::Component("audio"), "gain", "Gain", K::Number, "1.0"),
        F::new(T::Component("audio"), "looped", "Loop", K::Bool, "false"),
        F::new(
            T::Component("audio"),
            "playing",
            "Play on load",
            K::Bool,
            "false",
        ),
        F::new(
            T::Component("audio"),
            "enabled",
            "Audio enabled",
            K::Bool,
            "true",
        ),
    ]
}
pub(super) fn effects(kind: C, item: &serde_json::Value) -> Vec<F> {
    let field =
        |key, label, input, default| F::new(T::Component(kind.key()), key, label, input, default);
    let enabled = field("enabled", "Enabled", K::Bool, "true");
    match kind {
        C::Animation => vec![
            field("clip", "Installed clip", K::Text, "null"),
            field("speed", "Playback speed", K::Number, "1"),
            field("looped", "Loop", K::Bool, "false"),
            field("playing", "Play on load", K::Bool, "false"),
        ],
        C::Lifetime => vec![field(
            "seconds",
            "Lifetime (s, up to 3600)",
            K::Number,
            "30",
        )],
        C::Steam | C::Water => vec![enabled],
        C::NavObstacle => vec![
            field("size", "Width, height, depth in m", K::Vector, "null"),
            field("affects_nav", "Affects navigation", K::Bool, "true"),
        ],
        C::Fade => {
            let mut list = vec![
                enabled,
                field("min_opacity", "Minimum opacity (0 to 1)", K::Number, "0"),
                field("max_opacity", "Maximum opacity (0 to 1)", K::Number, "1"),
                field(
                    "proximity",
                    "Use proximity radii and times",
                    K::Bool,
                    "false",
                ),
            ];
            if item
                .get("near_radius")
                .is_some_and(serde_json::Value::is_number)
            {
                list.extend([
                    field("near_radius", "Near radius (m)", K::Number, "3"),
                    field("far_radius", "Far radius (m)", K::Number, "6"),
                    field("fade_out_seconds", "Fade out (s)", K::Number, "1.5"),
                    field("fade_in_seconds", "Fade in (s)", K::Number, "3"),
                ]);
            } else {
                list.extend([
                    field("period_seconds", "Cycle period (s)", K::Number, "6"),
                    field("phase", "Cycle phase (0 to 1)", K::Number, "null"),
                ]);
            }
            list
        }
        C::Glow => vec![
            enabled,
            field("color", "Linear RGB (0 to 1)", K::Vector, "[1,0.86,0.6]"),
            field("intensity", "Intensity (0 to 8)", K::Number, "0.5"),
            field("range", "Range (0.05 to 64 m)", K::Number, "3"),
            field("socket", "Animated socket", K::Text, "null"),
            field("offset", "Local offset (m)", K::Vector, "[0,0,0]"),
            field("fade", "Follow fade opacity", K::Bool, "true"),
        ],
        C::Balloon => balloon(),
        C::Audio
        | C::Ai
        | C::Carry
        | C::Health
        | C::Interactable
        | C::Light
        | C::LightResponse
        | C::Material
        | C::NavAgent
        | C::NpcPistol => Vec::new(),
    }
}

fn balloon() -> Vec<F> {
    let field =
        |key, label, input, default| F::new(T::Component("balloon"), key, label, input, default);
    vec![
        field(
            "color",
            "Latex colour",
            K::Choice(&[
                "red",
                "royal_blue",
                "golden_yellow",
                "grass_green",
                "deep_purple",
                "orange",
                "pink",
            ]),
            "\"red\"",
        ),
        field("enabled", "Motion enabled", K::Bool, "true"),
        field("scale", "Scale (0.25 to 2)", K::Number, "1"),
        field(
            "string_length",
            "String length (0.15 to 4 m)",
            K::Number,
            "1.1",
        ),
        field("anchor", "Anchor in metres", K::Vector, "[0,0,0]"),
        field("offset", "Rest offset (m)", K::Vector, "[0,0,0]"),
        field("sway_amplitude", "Sway (m)", K::Number, "0.025"),
        field("bob_amplitude", "Bob (m)", K::Number, "0.012"),
        field("rotation_degrees", "Tilt (degrees)", K::Number, "3"),
        field("speed_hz", "Frequency (Hz)", K::Number, "0.19"),
        field("phase", "Phase (0 to 1)", K::Number, "null"),
        field("shared_phase", "Shared phase (0 to 1)", K::Number, "null"),
        field("shared_sway", "Shared sway (m)", K::Number, "0.007"),
    ]
}

const fn falloff(target: T) -> F {
    F::new(
        target,
        "falloff",
        "Falloff",
        K::Choice(&["smooth", "linear", "constant"]),
        "\"smooth\"",
    )
}

pub(super) fn source(
    index: usize,
    shape: crate::engine::level::LightShapeKind,
) -> Vec<(F, [f32; 4])> {
    use crate::engine::level::LightShapeKind;
    let t = T::Light(index);
    let mut fields = vec![
        (
            F::new(t, "offset", "Offset [X,Y,Z] m", K::Vector, "[0.0,0.0,0.0]"),
            [140.0, 97.0, 240.0, 11.0],
        ),
        (
            F::new(t, "color", "Linear RGB", K::Vector, "[1.0,0.96,0.88]"),
            [140.0, 110.0, 240.0, 11.0],
        ),
        (
            F::new(
                t,
                "shape",
                "Shape",
                K::Choice(&["point", "rect", "line"]),
                "\"point\"",
            ),
            [140.0, 123.0, 117.0, 11.0],
        ),
        (falloff(t), [263.0, 123.0, 117.0, 11.0]),
        (
            F::new(t, "intensity", "Intensity", K::Number, "1.0"),
            [140.0, 136.0, 117.0, 11.0],
        ),
        (
            F::new(t, "range", "Range m", K::Number, "6.0"),
            [263.0, 136.0, 117.0, 11.0],
        ),
        (
            F::new(t, "rotation_degrees", "Yaw degrees", K::Number, "0.0"),
            [140.0, 149.0, 117.0, 11.0],
        ),
        (
            F::new(t, "enabled", "Enabled", K::Bool, "true"),
            [263.0, 149.0, 117.0, 11.0],
        ),
        (
            F::new(t, "caustics", "Caustics", K::Bool, "false"),
            [270.0, 182.0, 110.0, 10.0],
        ),
    ];
    let left = [140.0, 162.0, 117.0, 11.0];
    match shape {
        LightShapeKind::Point => {}
        LightShapeKind::Rect => {
            fields.push((
                F::new(t, "half_width", "Half width m", K::Number, "0.3"),
                left,
            ));
            fields.push((
                F::new(t, "half_depth", "Half depth m", K::Number, "0.15"),
                [263.0, 162.0, 117.0, 11.0],
            ));
        }
        LightShapeKind::Line => {
            fields.push((F::new(t, "length", "Length m", K::Number, "0.6"), left));
        }
    }
    fields
}
pub(super) fn player() -> Vec<F> {
    vec![
        F::new(T::Spawn, "x", "Player start X (m)", K::Number, "0.0"),
        F::new(T::Spawn, "z", "Player start Z (m)", K::Number, "0.0"),
        F::new(
            T::Spawn,
            "yaw_degrees",
            "Facing (degrees)",
            K::Number,
            "0.0",
        ),
    ]
}

pub(super) fn finishes() -> Vec<F> {
    vec![
        F::new(
            T::Defaults,
            "floor",
            "Default surface material",
            K::Text,
            "\"core:carpet_beige_01\"",
        ),
        F::new(
            T::Defaults,
            "wall",
            "Default wall material",
            K::Text,
            "\"core:wallpaper_yellow_01\"",
        ),
        F::new(
            T::Defaults,
            "ceiling",
            "Default ceiling material",
            K::Text,
            "\"core:ceiling_panel_01\"",
        ),
        F::new(
            T::Defaults,
            "floor_shine",
            "Floor shine 0..1",
            K::Number,
            "null",
        ),
        F::new(
            T::Defaults,
            "wall_shine",
            "Wall shine 0..1",
            K::Number,
            "null",
        ),
        F::new(
            T::Defaults,
            "ceiling_shine",
            "Ceiling shine 0..1",
            K::Number,
            "null",
        ),
    ]
}

pub(super) fn map() -> Vec<F> {
    vec![
        F::new(T::Map, "name", "Level name (Pause)", K::Text, "\"\""),
        F::new(T::Map, "saving", "Gameplay saves", K::Bool, "false"),
        F::new(
            T::MapPresentation,
            "visual_style",
            "Visual style: map lock",
            K::Choice(&["unlocked", "standard", "crt", "legacy", "vhs"]),
            "\"unlocked\"",
        ),
        F::new(
            T::MapPresentation,
            "texture_filtering",
            "Texture filtering: map lock",
            K::Choice(&["unlocked", "low", "medium", "high"]),
            "\"unlocked\"",
        ),
        F::new(T::Presentation, "exposure", "Exposure", K::Number, "1.0"),
        F::new(
            T::Presentation,
            "tone_knee",
            "Tone shoulder",
            K::Number,
            "0.75",
        ),
        F::new(
            T::Presentation,
            "saturation",
            "Saturation",
            K::Number,
            "1.03",
        ),
        F::new(T::Presentation, "contrast", "Contrast", K::Number, "1.02"),
        F::new(
            T::Fog,
            "color",
            "Fog colour [R,G,B]",
            K::Vector,
            "[0.6,0.63,0.68]",
        ),
        F::new(T::Fog, "density", "Fog density", K::Number, "0.0095"),
        F::new(T::Fog, "reference_y", "Fog reference Y", K::Number, "2.0"),
        F::new(T::Fog, "height_gain", "Fog height gain", K::Number, "0.045"),
    ]
}

/// Independent recovery and presentation switches, stored in the map's reusable rules value.
pub(super) fn health() -> Vec<F> {
    vec![
        F::new(
            T::Health,
            "enabled",
            "Enable health for this map",
            K::Bool,
            "false",
        ),
        F::new(
            T::Health,
            "player_max_hp",
            "Player maximum HP",
            K::WholeNumber,
            "6",
        ),
        F::new(
            T::Health,
            "player_starting_hp",
            "Player starting HP",
            K::WholeNumber,
            "6",
        ),
        F::new(
            T::Health,
            "regeneration",
            "Automatic regeneration",
            K::Bool,
            "false",
        ),
        F::new(
            T::Health,
            "health_kits",
            "Allow health kits",
            K::Bool,
            "true",
        ),
        F::new(
            T::Health,
            "show_player_health",
            "Show player HUD",
            K::Bool,
            "true",
        ),
        F::new(
            T::Health,
            "regeneration_hp_per_second",
            "Regeneration HP / second",
            K::Number,
            "1.0",
        ),
        F::new(
            T::Health,
            "regeneration_delay_seconds",
            "Delay after damage (seconds)",
            K::Number,
            "5.0",
        ),
        F::new(
            T::Health,
            "damage_cooldown_seconds",
            "Hit protection (seconds)",
            K::Number,
            "0.0",
        ),
    ]
}

pub(super) fn entity_health() -> Vec<F> {
    vec![
        F::new(
            T::Component("health"),
            "immortal",
            "Immortal",
            K::Bool,
            "false",
        ),
        F::new(
            T::Component("health"),
            "max_hp",
            "Maximum HP",
            K::WholeNumber,
            "6",
        ),
        F::new(
            T::Component("health"),
            "starting_hp",
            "Starting HP",
            K::WholeNumber,
            "6",
        ),
    ]
}

pub(super) fn tools() -> Vec<F> {
    vec![
        F::new(T::Tools, "crowbar", "Give player crowbar", K::Bool, "false"),
        F::new(
            T::Tools,
            "pistol",
            "Give player starter pistol",
            K::Bool,
            "false",
        ),
        F::new(
            T::Tools,
            "damage_hp",
            "Crowbar damage (HP)",
            K::WholeNumber,
            "2",
        ),
        F::new(
            T::Tools,
            "reach_m",
            "Crowbar reach (metres)",
            K::Number,
            "1.75",
        ),
        F::new(
            T::Tools,
            "swings_per_second",
            "Crowbar swings / second",
            K::Number,
            "1.8",
        ),
    ]
}

pub(super) fn npc_pistol() -> Vec<F> {
    let owner = T::Component("npc_pistol");
    vec![
        F::new(owner, "enabled", "Enable NPC firing", K::Bool, "false"),
        F::new(
            owner,
            "targets",
            "Target NPC instance IDs",
            K::InstanceIds,
            "[]",
        ),
    ]
}

pub(super) fn mode() -> Vec<F> {
    vec![
        F::new(T::GameMode, "name", "Mode name", K::Text, "\"Custom mode\""),
        F::new(
            T::GameMode,
            "walk_speed",
            "Walk speed (m/s, 1-10)",
            K::Number,
            "3.75",
        ),
    ]
}

pub(super) const fn horde() -> [F; 7] {
    let mode = T::ZombieHorde;
    [
        F::new(
            mode,
            "zombies_per_round",
            "Zombies per round",
            K::WholeNumber,
            "20",
        ),
        F::new(
            mode,
            "initial_speed_mps",
            "Starting speed (m/s)",
            K::Number,
            "1",
        ),
        F::new(
            mode,
            "speed_increase_per_round_mps",
            "Speed gain per round (m/s)",
            K::Number,
            "0.1",
        ),
        F::new(mode, "speed_cap_mps", "Speed cap (m/s)", K::Number, "5"),
        F::new(
            mode,
            "initial_health_hp",
            "Starting health (HP)",
            K::WholeNumber,
            "18",
        ),
        F::new(
            mode,
            "health_increase_per_round_hp",
            "Health gain per round (HP)",
            K::WholeNumber,
            "2",
        ),
        F::new(
            mode,
            "health_cap_hp",
            "Health cap (HP)",
            K::WholeNumber,
            "54",
        ),
    ]
}

pub(super) fn horde_hint(key: &str) -> &'static str {
    match key {
        "zombies_per_round" => "Whole number from 1 to 256.",
        "round_delay_seconds" => {
            "0-3600 s. Blank keeps normal spawn spacing. 0 spawns immediately."
        }
        "initial_speed_mps" | "speed_cap_mps" => {
            "0.1-10 m/s. Starting speed cannot exceed the cap."
        }
        "speed_increase_per_round_mps" => "0-10 m/s per round.",
        "initial_health_hp" | "health_cap_hp" => {
            "1-1000 whole HP. Starting health cannot exceed the cap."
        }
        "health_increase_per_round_hp" => "0-1000 whole HP per round.",
        "points_per_kill" => "1-1000 points per direct player kill.",
        _ => "Enter a finite number. Cmd/Ctrl A clears.",
    }
}

pub(super) const fn horde_kill_points() -> F {
    F::new(
        T::ZombieHorde,
        "points_per_kill",
        "Points per kill",
        K::WholeNumber,
        "100",
    )
}

pub(super) const fn horde_reward_price() -> F {
    F::new(
        T::HordeReward,
        "price",
        "Price (points)",
        K::WholeNumber,
        "100",
    )
}
