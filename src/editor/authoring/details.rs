//! Numeric controls for structures that do not use the transform gizmo.
use super::{Field, choice, flag, number, options, text};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Detail {
    HalfWall,
    VoidBox,
    Archway,
    Opening,
    Door,
    Ladder,
    Threshold,
    Baseboard,
    Decal,
    WeatherAlternate,
    WeatherCycle,
    Emission,
    Effect,
    FogRegion,
    GroundFog,
    GeometryIntent,
    Timer,
}

impl Detail {
    pub(in crate::editor) const fn name(self) -> &'static str {
        match self {
            Self::HalfWall => "half-wall",
            Self::VoidBox => "void-box",
            Self::Archway => "archway",
            Self::Opening => "opening",
            Self::Door => "door",
            Self::Ladder => "ladder",
            Self::Threshold => "threshold",
            Self::Baseboard => "baseboard",
            Self::Decal => "decal",
            Self::WeatherAlternate => "weather-alternate",
            Self::WeatherCycle => "weather-cycle",
            Self::Emission => "animated-emission",
            Self::Effect => "steam",
            Self::FogRegion => "fog-region",
            Self::GroundFog => "ground-fog",
            Self::GeometryIntent => "geometry-intent",
            Self::Timer => "timer",
        }
    }

    pub(super) const fn title(self) -> &'static str {
        match self {
            Self::HalfWall => "Half wall",
            Self::VoidBox => "Void box / face policy",
            Self::Archway => "Freestanding archway",
            Self::Opening => "Wall cut / door, window, passage or vent",
            Self::Door => "Door leaf, frame and motion",
            Self::Ladder => "Ladder / climb volume",
            Self::Threshold => "Threshold",
            Self::Baseboard => "Manual baseboard",
            Self::Decal => "Decal / placement and alignment",
            Self::WeatherAlternate => "Alternate snowfall",
            Self::WeatherCycle => "Weather cycle",
            Self::Emission => "Material pulse / flicker",
            Self::Effect => "Steam effect",
            Self::FogRegion => "Regional fog",
            Self::GroundFog => "Ground fog",
            Self::GeometryIntent => "Geometry review area",
            Self::Timer => "Timer",
        }
    }

    pub(super) const fn collection(self) -> &'static str {
        match self {
            Self::HalfWall => "half_walls",
            Self::VoidBox => "void_walls",
            Self::Archway => "archways",
            Self::Opening => "openings",
            Self::Door => "doors",
            Self::Ladder => "ladders",
            Self::Threshold => "thresholds",
            Self::Baseboard => "baseboards",
            Self::Decal => "decals",
            Self::WeatherAlternate => "weather_alternate",
            Self::WeatherCycle => "weather_cycle",
            Self::Emission => "animated_emissions",
            Self::Effect => "effects",
            Self::FogRegion => "fog_regions",
            Self::GroundFog => "ground_fog",
            Self::GeometryIntent => "geometry_intent",
            Self::Timer => "timers",
        }
    }

    pub(super) fn fields(self) -> Vec<Field> {
        match self {
            Self::GeometryIntent => geometry_intent(),
            Self::Timer => vec![
                text("/id", "Timer ID", ""),
                number("/seconds", "Period in seconds", "1"),
                flag("/repeat", "Repeat after each event", "false"),
                flag("/autostart", "Start on load and reset", "false"),
            ],
            Self::HalfWall | Self::Archway => self.solid(),
            Self::VoidBox => void_box(),
            Self::Door => door(),
            Self::Opening => vec![
                options(
                    "/kind",
                    "Wall cut",
                    &["door", "window", "passage", "vent"],
                    "door",
                ),
                options(
                    "/shape",
                    "Profile",
                    &["rectangle", "arch", "floor_arch"],
                    "rectangle",
                ),
                number("/offset", "Along wall from start m", "0.5"),
                number("/width", "Clear width m", "1.2"),
                number("/height", "Crown or flat height m", "2.1"),
                number("/sill", "Sill above wall base m", "0"),
                flag("/solid", "Solid barrier", "false"),
                text("/glass", "Glass / blank = bare", ""),
                number("/glass_shine", "Pane shine 0..1", ""),
            ],
            Self::Ladder => vec![
                number("/x", "Minimum X m", "1"),
                number("/z", "Minimum Z m", "1"),
                number("/width", "Climb width m", "1"),
                number("/depth", "Climb depth m", "0.6"),
                number("/bottom_y", "Bottom world Y m", "0"),
                number("/top_y", "Top world Y m", "2.5"),
                number("/facing_degrees", "Facing degrees", "0"),
            ],
            Self::Threshold | Self::Baseboard => self.strip(),
            Self::Decal => vec![
                options(
                    "/surface",
                    "Supporting face",
                    &[
                        "floor",
                        "ceiling",
                        "wall_north",
                        "wall_south",
                        "wall_west",
                        "wall_east",
                    ],
                    "floor",
                ),
                options("/align", "Alignment", &["none", "ceiling_grid"], "none"),
                text("/material", "Decal material", ""),
                number("/x", "Centre X m", "2"),
                number("/y", "World Y m", "0"),
                number("/z", "Centre Z m", "2"),
                number("/width", "Width m", "1"),
                number("/height", "Height m", "1"),
                number("/rotation_degrees", "Rotation degrees", "0"),
                number("/opacity", "Opacity 0..1", "1"),
            ],
            Self::WeatherAlternate => super::Tool::Weather.environment_fields(),
            Self::WeatherCycle => vec![
                flag("/enabled", "Cycle enabled", "false"),
                number("/min_strength", "Minimum strength 0..1", "0"),
                number("/max_strength", "Maximum strength 0..1", "1"),
                number("/period_seconds", "Cycle period s", "60"),
                number("/transition_seconds", "Transition time s", "4"),
            ],
            Self::Emission => vec![
                text("/material", "Material or fixture", ""),
                choice(
                    "/effect",
                    "Animation",
                    &["pulse", "flicker"],
                    "Pulse (default)",
                ),
                number("/hz", "Rate Hz / inherit", ""),
                number("/depth", "Modulation depth 0..1", ""),
                number("/phase", "Phase / inherit", ""),
            ],
            Self::Effect => steam(),
            Self::FogRegion | Self::GroundFog => self.fog(),
        }
    }

    fn solid(self) -> Vec<Field> {
        let mut fields = vec![
            number("/x", "Minimum X m", "1"),
            number("/z", "Minimum Z m", "1"),
            number("/width", "Width m", "3"),
            number("/depth", "Depth m", "0.2"),
            number("/y", "Base Y m / floor", ""),
            number(
                "/height",
                "Height m",
                if self == Self::Archway { "2.6" } else { "1" },
            ),
            text("/material", "Wall finish / inherit", ""),
            number("/shine", "Wall shine 0..1", ""),
        ];
        if self == Self::Archway {
            fields.extend([
                number("/opening_width", "Opening width m", "1.8"),
                number("/opening_height", "Opening height m", "2.2"),
                number("/arch_rise", "Arch rise m", "0.5"),
                text("/reveal_material", "Reveal / inherit", ""),
                number("/reveal_shine", "Reveal shine 0..1", ""),
            ]);
        } else {
            fields.extend([
                text("/end_material", "End finish / inherit", ""),
                number("/end_shine", "End shine 0..1", ""),
                text("/cap_material", "Top finish / inherit", ""),
                number("/cap_shine", "Top shine 0..1", ""),
            ]);
        }
        fields
    }

    fn strip(self) -> Vec<Field> {
        let manual = self == Self::Baseboard;
        let mut fields = vec![
            number("/x", "Start X m", "1"),
            number("/z", "Start Z m", "1"),
            number("/length", "Length m", "2"),
            number("/rotation_degrees", "Rotation degrees", "0"),
            number("/y", "World Y m / floor", ""),
            number("/height", "Height m", if manual { "0.09" } else { "0.012" }),
            number(
                "/thickness",
                "Thickness m",
                if manual { "0.018" } else { "0.06" },
            ),
            text("/material", "Finish / inherit", ""),
            number("/shine", "Shine 0..1", ""),
        ];
        if manual {
            fields.push(options(
                "/uv_projection",
                "UV projection",
                &["wall", "floor_fold"],
                "wall",
            ));
            fields.extend([
                number("/uv_offset", "Texture origin m", "0"),
                number("/miters/0", "Start miter ratio / square", ""),
                number("/miters/1", "End miter ratio / square", ""),
            ]);
        }
        fields
    }

    fn fog(self) -> Vec<Field> {
        let ground = self == Self::GroundFog;
        let mut fields = vec![
            text("/id", "Region ID", ""),
            number("/density", "Fog density", "0.1"),
            number("/falloff_m", "Edge falloff m / auto", ""),
            number("/min/0", "Minimum X m", "0"),
            number("/max/0", "Maximum X m", "4"),
        ];
        if ground {
            fields.extend([
                number("/min/1", "Minimum Z m", "0"),
                number("/max/1", "Maximum Z m", "4"),
                number("/ground_y", "Ground Y m", "0"),
                number("/height", "Height m", "0.4"),
            ]);
        } else {
            fields.extend([
                number("/min/1", "Minimum Y m", "0"),
                number("/max/1", "Maximum Y m", "2"),
                number("/min/2", "Minimum Z m", "0"),
                number("/max/2", "Maximum Z m", "4"),
                number("/ground_y", "Ground Y m / auto", ""),
                number("/top_y", "Top Y m / auto", ""),
            ]);
        }
        fields.extend(super::colour_fields());
        fields
    }
}

fn geometry_intent() -> Vec<Field> {
    vec![
        choice(
            "/check",
            "Local warning to accept",
            &[
                "room-leak",
                "missing-wall",
                "floor-edge-drop",
                "ramp-side-escape",
                "region-multiple-storeys",
                "deep-recess-exit",
                "prop-no-collision",
                "ghost-collider",
                "curve-coarse",
                "ceiling-plane-seam",
                "coplanar-sliver",
                "door-solid-intrusion",
                "floor-footprint-crack",
                "floor-plane-seam",
                "material-ceiling-continuity",
                "material-wall-corner-phase",
                "opening-connection-step",
                "opening-headroom",
                "opening-player-width",
                "overlap-emission",
                "prop-duplicate",
                "prop-layer-coplanar",
                "ramp-steep-review",
                "route-headroom",
                "route-landing",
                "route-player-width",
                "spawn-outside-room",
                "thickness-step",
                "wall-ceiling-seam",
                "wall-floor-seam",
                "wall-joint-step",
                "wall-joint-step-review",
                "wall-joint-thickness-step",
            ],
            "All local warnings",
        ),
        number("/x", "West X m", "0"),
        number("/z", "North Z m", "0"),
        number("/width", "Width m", "1"),
        number("/depth", "Depth m", "1"),
        text("/note", "Why this area is intentional", ""),
    ]
}

fn void_box() -> Vec<Field> {
    vec![
        text("/id", "Box ID / optional", ""),
        number("/min/0", "Minimum X m", "1"),
        number("/min/1", "Minimum Y m", "0"),
        number("/min/2", "Minimum Z m", "1"),
        number("/max/0", "Maximum X m", "2"),
        number("/max/1", "Maximum Y m", "1"),
        number("/max/2", "Maximum Z m", "2"),
        text("/material", "Wall finish", "core:wallpaper_yellow_01"),
        options(
            "/faces",
            "Visible faces",
            &["inward", "outward", "both"],
            "inward",
        ),
        flag("/solid", "Blocks movement", "true"),
        flag("/occludes", "Blocks visibility", "true"),
    ]
}

fn door() -> Vec<Field> {
    vec![
        options(
            "/kind",
            "Leaf style",
            &["interior", "sauna", "restroom"],
            "interior",
        ),
        text("/material", "Leaf finish / inherit", ""),
        text("/frame_material", "Frame finish / inherit", ""),
        text("/handle_material", "Handle finish / inherit", ""),
        number("/frame_depth", "Frame depth m / auto", ""),
        number("/frame_center", "Frame centre offset m / auto", ""),
        number("/thickness", "Leaf thickness m", "0.045"),
        options("/open_direction", "Pivot side", &["left", "right"], "left"),
        flag("/bidirectional", "Opens both ways", "false"),
        number("/swing_degrees", "Swing degrees", "90"),
        number("/open_speed_degrees", "Opening degrees per second", "120"),
        number("/close_speed_degrees", "Closing degrees per second", ""),
        options(
            "/initial_state",
            "Initial pose",
            &["closed", "open"],
            "closed",
        ),
        flag("/locked", "Locked", "false"),
        options(
            "/obstruction",
            "On obstruction",
            &["stop", "reverse"],
            "stop",
        ),
    ]
}

fn steam() -> Vec<Field> {
    vec![
        text("/id", "Steam ID / auto", ""),
        options("/kind", "Effect", &["steam"], "steam"),
        number("/x", "X m", "2"),
        number("/y", "World Y m", "0"),
        number("/z", "Z m", "2"),
        number("/width", "Width m", "0.8"),
        number("/depth", "Depth m", "0.8"),
        number("/height", "Height m", "1.6"),
        number("/count", "Particle count", "24"),
        number("/size", "Particle size m", "0.35"),
        number("/drift", "Drift", "0"),
        number("/lifetime_seconds", "Lifetime s", "3"),
        text("/material", "Particle finish / inherit", ""),
        flag("/enabled", "Enabled", "true"),
    ]
}
