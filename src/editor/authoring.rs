//! Focused source forms: complete records are validated before admission.
mod apply;
mod circulation;
mod creatures;
pub(super) mod decks;
mod details;
mod draft;
mod elevators;
mod fields;
mod frosting;
mod generators;
mod routes;
mod sheets;
mod walls;
mod wiring;

pub(super) use details::Detail;
pub(super) use draft::Draft;
use draft::{ADJACENT_ROOM_DEPTH, default_room, form_fields, room_anchor, set_path};
pub(super) use fields::catalog_choices;

use super::{
    App,
    actions::Popup,
    ui::{self, Action, Hit, Paint},
};
use serde_json::Value;
pub(super) use sheets::{draw, draw_trim_finish};
use std::borrow::Cow;

pub(super) const TRIM_FINISH_PAGE_SIZE: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Hub,
    Section(Section),
    Reset(usize),
    PathPoint(bool),
    Open(Tool),
    Create(Tool),
    EditFields,
    Field(usize),
    Page(bool),
    Cycle(usize),
    ToggleWall(usize),
    ReverseWall,
    RibbedGlazing,
    RemovePane,
    Frosting,
    ResetFrosting,
    Record(bool),
    New,
    Preview,
    Apply,
    Delete,
    Slice,
    RouteStep(&'static str),
    ElevatorStop(bool),
    EditElevator(usize),
    NativeList(&'static str),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    Rooms,
    Structure,
    Effects,
    Behavior,
}

impl Section {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Rooms => "rooms",
            Self::Structure => "structure",
            Self::Effects => "effects",
            Self::Behavior => "behavior",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tool {
    Detail(Detail),
    Wall,
    WallSegment,
    Light,
    Shaft,
    Feltling,
    TallGuest,
    Elevator,
    Recess,
    Surround,
    Glazing,
    EmptyWindow,
    RailPath,
    Tunnel,
    Column,
    Pillar,
    ArcWall,
    WallTrim,
    Room,
    Deck,
    Ramp,
    Stairs,
    Rail,
    Water,
    Sky,
    Weather,
    Sun,
    Ceiling,
    AcousticMaterial,
    LocalFloor,
    GlobalPatch,
    GlobalRegion,
    Route,
    Logic,
    Connection,
    Arrival,
}
#[derive(Clone, Copy)]
enum Kind {
    Number,
    Text,
    Choice {
        options: &'static [&'static str],
        fallback: &'static str,
    },
    Bool,
    Level,
    Arrival,
    InitialStop,
}
#[derive(Clone)]
struct Field {
    path: Cow<'static, str>,
    label: &'static str,
    kind: Kind,
    default: &'static str,
}
const fn number(path: &'static str, label: &'static str, default: &'static str) -> Field {
    Field {
        path: Cow::Borrowed(path),
        label,
        kind: Kind::Number,
        default,
    }
}
const fn text(path: &'static str, label: &'static str, default: &'static str) -> Field {
    Field {
        path: Cow::Borrowed(path),
        label,
        kind: Kind::Text,
        default,
    }
}
const fn flag(path: &'static str, label: &'static str, default: &'static str) -> Field {
    Field {
        path: Cow::Borrowed(path),
        label,
        kind: Kind::Bool,
        default,
    }
}
const fn choice(
    path: &'static str,
    label: &'static str,
    options: &'static [&'static str],
    fallback: &'static str,
) -> Field {
    Field {
        path: Cow::Borrowed(path),
        label,
        kind: Kind::Choice { options, fallback },
        default: "",
    }
}
const fn options(
    path: &'static str,
    label: &'static str,
    values: &'static [&'static str],
    default: &'static str,
) -> Field {
    let mut field = choice(path, label, values, "");
    field.default = default;
    field
}

const fn colour_fields() -> [Field; 3] {
    [
        number("/color/0", "Red 0..1 / inherit RGB", ""),
        number("/color/1", "Green 0..1 / inherit RGB", ""),
        number("/color/2", "Blue 0..1 / inherit RGB", ""),
    ]
}

impl Tool {
    const fn title(self) -> &'static str {
        match self {
            Self::Detail(detail) => detail.title(),
            Self::Wall => "Wall / rectangular footprint",
            Self::WallSegment => "Wall / exact endpoints",
            Self::Light => "Light / numeric placement",
            Self::Shaft => "Stair shaft / numeric cut",
            Self::Feltling => "Native Feltling / feet coordinates",
            Self::TallGuest => "Native Tall Guest / feet coordinates",
            Self::Elevator => "Elevator / floor travel",
            Self::Recess => "Wall recess / TV niche",
            Self::Surround => "Door / window surround",
            Self::Glazing => "Glazed window / storefront lite",
            Self::EmptyWindow => "Add empty window",
            Self::RailPath => "Railing / fence path",
            Self::Tunnel => "Passage / crouch tunnel",
            Self::Column => "Rectangular pillar",
            Self::Pillar => "Circular pillar",
            Self::ArcWall => "Curved wall",
            Self::WallTrim => "Automatic wall trim",
            Self::Room => "Room / size and elevation",
            Self::Deck => "Suspended deck",
            Self::Ramp => "Ramp",
            Self::Stairs => "Staircase",
            Self::Rail => "Guardrail",
            Self::Water => "Water volume",
            Self::Sky => "Sky",
            Self::Weather => "Snow / weather",
            Self::Sun => "Directional light",
            Self::Ceiling => "Room ceiling / acoustics",
            Self::AcousticMaterial => "Acoustic material",
            Self::LocalFloor => "Selected room override",
            Self::GlobalPatch => "GLOBAL surface patch",
            Self::GlobalRegion => "GLOBAL surface region",
            Self::Route => "Actor route / ordered steps",
            Self::Logic => "Logic nodes",
            Self::Connection => "Wiring / linked exits",
            Self::Arrival => "Arrival markers",
        }
    }
    const fn environment_preview(self) -> bool {
        matches!(
            self,
            Self::Sky
                | Self::Weather
                | Self::Sun
                | Self::Light
                | Self::Detail(
                    Detail::Emission
                        | Detail::WeatherAlternate
                        | Detail::WeatherCycle
                        | Detail::GroundFog
                        | Detail::FogRegion
                )
        )
    }

    const fn collection(self) -> &'static str {
        match self {
            Self::Detail(detail) => detail.collection(),
            Self::Light => "ceiling_lights",
            Self::Elevator => "elevators",
            Self::Recess | Self::Surround | Self::Glazing | Self::EmptyWindow => "openings",
            Self::Tunnel => "tunnels",
            Self::Column => "columns",
            Self::Pillar => "pillars",
            Self::ArcWall => "arc_walls",
            Self::Wall | Self::WallTrim => "walls",
            Self::WallSegment => "wall_segments",
            Self::Feltling | Self::TallGuest => "props",
            Self::Deck => "void_walls",
            Self::Ramp => "ramps",
            Self::Stairs => "stairs",
            Self::Rail | Self::RailPath => "guardrails",
            Self::Water => "water",
            Self::AcousticMaterial => "acoustic_materials",
            Self::Sky => "sky",
            Self::Weather => "weather",
            Self::Sun => "global_illuminators",
            Self::Shaft | Self::Room | Self::Ceiling | Self::LocalFloor => "rooms",
            Self::Route => "routes",
            Self::Logic => "logic_nodes",
            Self::Connection => "bindings",
            Self::Arrival => "arrivals",
            Self::GlobalPatch => "floor_patches",
            Self::GlobalRegion => "floor_regions",
        }
    }
    const fn singleton(self) -> bool {
        matches!(
            self,
            Self::Sky
                | Self::Weather
                | Self::Detail(Detail::WeatherAlternate | Detail::WeatherCycle)
        )
    }
    fn pillar_fields(self) -> Vec<Field> {
        let mut fields = vec![
            number(
                "/x",
                if self == Self::Column {
                    "X / minimum corner"
                } else {
                    "Centre X"
                },
                "0",
            ),
            number(
                "/z",
                if self == Self::Column {
                    "Z / minimum corner"
                } else {
                    "Centre Z"
                },
                "0",
            ),
        ];
        if self == Self::Column {
            fields.extend([
                number("/width", "Width m", "0.6"),
                number("/depth", "Depth m", "0.6"),
            ]);
        } else {
            fields.extend([
                number("/radius", "Radius m", "0.35"),
                number("/segments", "Segments / automatic", ""),
            ]);
        }
        fields.extend([
            number("/y", "Base Y / blank = floor", ""),
            number("/height", "Height / blank = ceiling", ""),
            text("/material", "Wall finish / inherit", ""),
        ]);
        if self == Self::ArcWall {
            fields.extend([
                number("/thickness", "Wall thickness m", "0.3"),
                number("/start_degrees", "Start degrees", "0"),
                number("/sweep_degrees", "Signed sweep degrees", "90"),
            ]);
        }
        fields.extend([
            number("/shine", "Surface shine 0..1", ""),
            text("/cap_material", "Cap / inherit", ""),
            number("/cap_shine", "Cap shine 0..1", ""),
        ]);
        if self == Self::ArcWall {
            fields.extend([
                text("/inner_material", "Inside finish / inherit", ""),
                number("/inner_shine", "Inside shine 0..1", ""),
                text("/outer_material", "Outside finish / inherit", ""),
                number("/outer_shine", "Outside shine 0..1", ""),
                text("/end_material", "End finish / inherit", ""),
                number("/end_shine", "End shine 0..1", ""),
            ]);
        }
        fields.extend(trim_fields());
        fields
    }
    fn fields(self) -> Vec<Field> {
        match self {
            Self::Feltling | Self::TallGuest => Vec::new(),
            Self::Detail(detail) => detail.fields(),
            Self::Wall => wall_fields(None),
            Self::WallSegment => walls::fields(),
            Self::Shaft => shaft_fields(),
            Self::Deck => decks::fields(),
            Self::Light => light_fields(),
            Self::Recess
            | Self::Surround
            | Self::Glazing
            | Self::EmptyWindow
            | Self::RailPath
            | Self::Tunnel => generators::fields(self),
            Self::Column | Self::Pillar | Self::ArcWall => self.pillar_fields(),
            Self::WallTrim => {
                let mut fields = vec![text(
                    "/wall_selection",
                    "Wall numbers (comma separated)",
                    "1",
                )];
                fields.extend(trim_fields());
                fields
            }
            Self::Room => room_fields(),
            Self::Elevator => elevators::fields(None),
            Self::Route => route_header_fields(),
            Self::Logic => wiring::node_fields(),
            Self::Connection => wiring::fields(),
            Self::Arrival => wiring::arrival_fields(),
            Self::Ramp => vec![
                number("/x", "X", "0"),
                number("/z", "Z", "0"),
                number("/width", "Width m", "3"),
                number("/depth", "Depth m", "1"),
                number("/offset_y", "Room-relative Y", "0"),
                number("/rise", "Signed rise m", "0.5"),
                text("/material", "Surface material", ""),
                text("/edge_material", "Side material", ""),
                number("/shine", "Surface shine 0..1", ""),
                number("/edge_shine", "Side shine 0..1", ""),
            ],
            Self::Stairs => stair_fields(),
            Self::Rail => rail_fields(),
            Self::Water => water_fields("2"),
            Self::Sky | Self::Weather | Self::Sun => self.environment_fields(),
            Self::Ceiling => ceiling_fields(),
            Self::AcousticMaterial => vec![
                text("/material", "Existing material ID", "core:carpet_beige_01"),
                number("/absorption/0", "Low absorption 0..1", "0.2"),
                number("/absorption/1", "Mid absorption 0..1", "0.65"),
                number("/absorption/2", "High absorption 0..1", "0.9"),
                number("/transmission", "Solid transmission 0..1", "0.1"),
            ],
            Self::GlobalPatch => vec![
                number("/x", "X", "0"),
                number("/z", "Z", "0"),
                number("/width", "Width m", "2"),
                number("/depth", "Depth m", "2"),
                text("/material", "Material ID", "core:carpet_beige_01"),
                number("/shine", "Surface shine 0..1", ""),
            ],
            Self::GlobalRegion => vec![
                number("/x", "X", "0"),
                number("/z", "Z", "0"),
                number("/width", "Width m", "2"),
                number("/depth", "Depth m", "2"),
                number("/offset_y", "Offset on ALL carriers", "0"),
                text("/material", "Surface material ID", ""),
                text("/edge_material", "Edge material ID", ""),
                number("/shine", "Surface shine 0..1", ""),
                number("/edge_shine", "Edge shine 0..1", ""),
            ],
            Self::LocalFloor => vec![
                number("/x", "X", "0"),
                number("/z", "Z", "0"),
                number("/width", "Width m", "2"),
                number("/depth", "Depth m", "2"),
                number("/offset_y", "Offset from room base", "0"),
                text("/material", "Surface material ID", ""),
            ],
        }
    }
}
impl Tool {
    fn environment_fields(self) -> Vec<Field> {
        match self {
            Self::Sky => vec![
                text(
                    "/texture",
                    "Installed 2:1 texture ID",
                    "winter:tex_sky_aurora_01",
                ),
                number("/brightness", "Visual brightness", "1"),
                number("/ambient", "Ambient light", "0"),
                number("/ambient_color/0", "Ambient red / inherit RGB", ""),
                number("/ambient_color/1", "Ambient green / inherit RGB", ""),
                number("/ambient_color/2", "Ambient blue / inherit RGB", ""),
            ],
            Self::Weather => vec![
                options("/kind", "Weather", &["snow"], "snow"),
                number("/intensity", "Intensity", "1"),
                number("/storm_severity", "Storm severity", "0"),
                number("/visibility_m", "Visibility m", "5"),
                number("/wind/0", "Wind X m/s", "0.18"),
                number("/wind/1", "Wind Z m/s", "0.06"),
                number("/count", "Seed count", "1400"),
                number("/radius", "Radius m", "16"),
                number("/height", "Height m", "12"),
                number("/opacity", "Opacity", "0.85"),
                number("/size/0", "Minimum flake size m", "0.025"),
                number("/size/1", "Maximum flake size m", "0.075"),
                number("/speed/0", "Minimum speed m/s", "0.45"),
                number("/speed/1", "Maximum speed m/s", "1.05"),
                number("/fog_color/0", "Snow fog red", "0.68"),
                number("/fog_color/1", "Snow fog green", "0.73"),
                number("/fog_color/2", "Snow fog blue", "0.79"),
                text("/material", "Snowflake material", "core:snowflake_01"),
                flag(
                    "/pair_weather_resources",
                    "Copy count + finish to pair",
                    "false",
                ),
            ],
            Self::Sun => vec![
                text("/id", "Source ID", "editor_moon"),
                options(
                    "/kind",
                    "Source type",
                    &["directional", "sun", "moon"],
                    "moon",
                ),
                number("/azimuth_degrees", "Bearing degrees (0 = -Z)", "135"),
                number("/elevation_degrees", "Elevation above horizon", "45"),
                flag("/show_disc", "Show sun/moon texture", "true"),
                number(
                    "/visual/angular_size_degrees",
                    "Visual diameter degrees",
                    "6",
                ),
                number("/visual/brightness", "Visual brightness", "1"),
                number("/intensity", "Intensity", "0.2"),
                number("/color/0", "Red", "0.7"),
                number("/color/1", "Green", "0.8"),
                number("/color/2", "Blue", "1"),
                flag("/enabled", "Enabled", "true"),
                flag("/cast_shadows", "Cast shadows", "true"),
                flag("/bake", "Include in scene lighting", "true"),
                flag("/caustics", "Underwater caustics / inherit", ""),
                number("/angular_size_degrees", "Angular size degrees", "0.5"),
            ],
            Self::Detail(_)
            | Self::Wall
            | Self::WallSegment
            | Self::Light
            | Self::Shaft
            | Self::Feltling
            | Self::TallGuest
            | Self::Elevator
            | Self::Recess
            | Self::Surround
            | Self::Glazing
            | Self::EmptyWindow
            | Self::RailPath
            | Self::Tunnel
            | Self::Column
            | Self::Pillar
            | Self::ArcWall
            | Self::WallTrim
            | Self::Ramp
            | Self::Stairs
            | Self::Rail
            | Self::Water
            | Self::Ceiling
            | Self::AcousticMaterial
            | Self::LocalFloor
            | Self::GlobalPatch
            | Self::GlobalRegion
            | Self::Deck
            | Self::Route
            | Self::Logic
            | Self::Connection
            | Self::Arrival
            | Self::Room => Vec::new(),
        }
    }
}

fn water_fields(extent: &'static str) -> Vec<Field> {
    vec![
        number("/x", "X", "0"),
        number("/z", "Z", "0"),
        number("/width", "Width m / blank circle", extent),
        number("/depth", "Depth m / blank circle", extent),
        number("/surface_y", "World surface Y", "-0.2"),
        number("/bottom_y", "World bottom Y / auto", ""),
        flag("/swimming", "Swimming", "true"),
        number("/opacity", "Opacity / material", ""),
        text("/material", "Surface material", ""),
        number("/attenuation_per_metre", "Absorption per m", "0"),
        options("/shape", "Water shape", &["rect", "circle"], "rect"),
        number("/radius", "Circle radius / blank rect", ""),
        number("/motion/speed", "Ripple speed (0 holds)", "1"),
        number("/motion/strength", "Ripple strength 0..1", "0.35"),
        number("/motion/flow_speed", "Current m/s (0 still)", "0"),
        number(
            "/motion/direction_degrees",
            "Flow yaw: 0 north, 90 east",
            "0",
        ),
        choice("/sound_profile", "Water sounds", &["quiet_pool"], "Default"),
        number("/caustics/tint/0", "Caustics red", "1"),
        number("/caustics/tint/1", "Caustics green", "1"),
        number("/caustics/tint/2", "Caustics blue", "1"),
        number("/caustics/speed", "Caustics speed", "1.35"),
        number("/caustics/strength", "Caustics strength", "0.24"),
    ]
}

fn trim_fields() -> Vec<Field> {
    vec![
        choice(
            "/trim/placement",
            "Trim / Reset to inherit",
            &["bottom", "top", "both", "none"],
            "Material default",
        ),
        number("/trim/height", "Trim height m", "0.09"),
        number("/trim/thickness", "Trim thickness m", "0.018"),
        text("/trim/material", "Trim material / catalog ID", ""),
    ]
}

impl App {
    pub(super) fn start_room(&mut self) -> Result<(), String> {
        self.popup = Some(Popup::AuthoringForm(Box::new(Draft::new(
            self,
            Tool::Room,
            None,
        )?)));
        if !self.view.simple {
            return Ok(());
        }
        // Keep the established east proposal first. Failed checks do not
        // change source, history or the viewport.
        if self.apply_authoring_form(false).is_ok() {
            return Ok(());
        }
        if let Some(alternatives) = self.document.as_ref().and_then(|doc| {
            room_anchor(self, doc).map(|room| {
                let (left, _, near, far) = room.bounds();
                [
                    [
                        left - ADJACENT_ROOM_DEPTH,
                        near,
                        ADJACENT_ROOM_DEPTH,
                        room.depth,
                    ],
                    [
                        left,
                        near - ADJACENT_ROOM_DEPTH,
                        room.width,
                        ADJACENT_ROOM_DEPTH,
                    ],
                    [left, far, room.width, ADJACENT_ROOM_DEPTH],
                ]
            })
        }) {
            for [x, z, width, depth] in alternatives {
                if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
                    for (field, content) in &mut draft.fields {
                        let value = match field.path.as_ref() {
                            "/x" => x,
                            "/z" => z,
                            "/width" => width,
                            "/depth" => depth,
                            _ => continue,
                        };
                        *content = value.to_string();
                    }
                }
                if self.apply_authoring_form(false).is_ok() {
                    return Ok(());
                }
            }
        }
        self.popup = None;
        Err("No adjacent room fits. Select a room with an open edge and click Room again.".into())
    }

    pub(super) fn edit_animated_emission(
        &mut self,
        asset: &str,
        preset: Option<(f32, f32)>,
    ) -> Result<(), String> {
        use crate::engine::assets::AssetType;
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        if !self.catalog.get(asset).is_some_and(|entry| {
            matches!(
                entry.asset_type.as_str(),
                AssetType::MATERIAL | AssetType::LIGHT
            )
        }) {
            return Err("Choose an installed fixture or emissive material".into());
        }
        let index = doc
            .level()
            .animated_emissions
            .iter()
            .position(|item| item.material == asset);
        let mut draft = Draft::new(self, Tool::Detail(Detail::Emission), index)?;
        if index.is_none() {
            let (_, value) = draft
                .fields
                .iter_mut()
                .find(|(field, _)| field.path == "/material")
                .ok_or("Missing emission target field")?;
            asset.clone_into(value);
        }
        if let Some((hz, depth)) = preset {
            for (field, value) in &mut draft.fields {
                match field.path.as_ref() {
                    "/effect" => "flicker".clone_into(value),
                    "/hz" => *value = hz.to_string(),
                    "/depth" => *value = depth.to_string(),
                    _ => {}
                }
            }
        }
        self.popup = Some(Popup::AuthoringForm(Box::new(draft)));
        Ok(())
    }

    fn open_authoring_form(&mut self, tool: Tool, index: Option<usize>) -> Result<(), String> {
        self.popup = Some(Popup::AuthoringForm(Box::new(Draft::new(
            self, tool, index,
        )?)));
        Ok(())
    }

    /// A carrier change can require a new housing. Review the fixture,
    /// alignment and world height together before committing the change.
    pub(super) fn draft_light_mount(&mut self) -> Result<(), String> {
        use crate::engine::level::LightMount;
        let Some(super::document::ObjectId::Light(index)) = self.selected else {
            return Err("Select a fixture first".into());
        };
        let level = self
            .document
            .as_ref()
            .ok_or("Open a project first")?
            .level();
        let light = level
            .ceiling_lights
            .get(index)
            .ok_or("Fixture no longer exists")?;
        let (target, mount, housing) = match light.mount {
            LightMount::Ceiling => (LightMount::Wall, "wall", "core:pool_light_wall"),
            LightMount::Wall => (LightMount::Ceiling, "ceiling", "core:pool_light_round"),
        };
        let replacement = super::document::mounting::fixture_mount(&light.fixture) != target;
        let mut draft = Draft::new(self, Tool::Light, Some(index))?;
        for (field, value) in &mut draft.fields {
            match field.path.as_ref() {
                "/mount" => mount.clone_into(value),
                "/fixture" if replacement => housing.clone_into(value),
                "/align" => "none".clone_into(value),
                "/y" if target == LightMount::Wall && light.y.is_none() => {
                    *value = crate::engine::lighting::FixturePlacement::new(level)
                        .wall_fixture_y(light.x, light.z, None)
                        .to_string();
                }
                _ => {}
            }
        }
        self.popup = Some(Popup::AuthoringForm(Box::new(draft)));
        self.status = format!(
            "Review the {mount} fixture and height. Apply, then Align to surface to fit it."
        );
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "This handler owns only the authoring forms."
    )]
    pub(super) fn authoring_action(&mut self, action: Action) -> Result<bool, String> {
        if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
            draft.issue = None;
        }
        match action {
            Action::Author(Command::EditElevator(index)) => {
                self.open_authoring_form(Tool::Elevator, Some(index))?;
            }
            Action::Author(Command::NativeList(operation)) => self.edit_native_list(operation)?,
            Action::Author(Command::Hub) => self.popup = Some(Popup::Authoring(Section::Rooms)),
            Action::Author(Command::Section(section)) => {
                self.popup = Some(Popup::Authoring(section));
            }
            Action::Author(Command::Reset(index)) => {
                if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
                    draft.reset_attached_trim(index);
                    draft.reset_field(index)?;
                }
            }
            Action::Author(Command::PathPoint(add)) => {
                if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
                    draft.change_path(add)?;
                }
            }
            Action::Author(Command::Create(tool)) => {
                self.open_authoring_form(tool, None)?;
            }
            Action::Author(Command::Open(tool)) => {
                let index = generators::open_index(self, tool);
                self.open_authoring_form(tool, Some(index))?;
            }
            Action::Author(Command::Slice) => {
                if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
                    draft.slice_z = !draft.slice_z;
                }
            }
            Action::Author(Command::ElevatorStop(add)) => {
                if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
                    elevators::edit_stop(draft, add)?;
                }
            }
            Action::Author(Command::EditFields) => {
                self.discard_authoring_preview();
                self.status = "Editing fields. Changes are pending until Apply.".into();
            }
            Action::Author(Command::Field(index)) => self.select_authoring_field(index)?,
            Action::Author(Command::Cycle(index)) => self.cycle_wiring_field(index)?,
            Action::Author(Command::RibbedGlazing) => {
                if let Some(Popup::AuthoringForm(draft)) = self.popup.as_mut() {
                    generators::set_ribbed_glazing(draft);
                }
            }
            Action::Author(Command::RemovePane) => self.preview_pane_removal()?,
            Action::Author(Command::ResetFrosting) => self.change_frosting(None)?,
            Action::Author(Command::ReverseWall) => {
                if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
                    walls::reverse(draft)?;
                }
            }
            Action::Author(Command::ToggleWall(index)) => {
                if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
                    draft.toggle_wall(index);
                }
            }
            Action::Author(Command::Page(next)) => {
                if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
                    draft.page = if next {
                        draft.page.saturating_add(1)
                    } else {
                        draft.page.saturating_sub(1)
                    };
                    draft.active = None;
                }
            }
            Action::Author(Command::Record(next)) => {
                let Some(Popup::AuthoringForm(draft)) = &self.popup else {
                    return Ok(true);
                };
                let doc = self.document.as_ref().ok_or("Open a project first")?;
                let index = draft.adjacent_record(doc, next);
                self.open_authoring_form(draft.tool, Some(index))?;
            }
            Action::Author(Command::New) => {
                let Some(Popup::AuthoringForm(draft)) = &self.popup else {
                    return Ok(true);
                };
                self.open_authoring_form(draft.tool, None)?;
            }
            Action::Author(Command::Preview | Command::Frosting) => {
                self.checked_authoring_form(false)?;
            }
            Action::Author(Command::Apply) => self.checked_authoring_form(true)?,
            Action::Author(Command::RouteStep(kind)) => self.edit_authoring_route(kind)?,
            Action::Author(Command::Delete) => self.delete_authoring_record()?,
            Action::TrimFinish(index) => self.choose_trim_finish(index)?,
            _ => return Ok(false),
        }
        Ok(true)
    }
    fn choose_trim_finish(&mut self, index: usize) -> Result<(), String> {
        let Some(Popup::TrimFinish { draft, page }) = self.popup.take() else {
            return Ok(());
        };
        let Some(id) = catalog_choices(self, &draft).get(index).cloned() else {
            self.popup = Some(Popup::TrimFinish { draft, page });
            return Err("Catalog selection expired; reopen the list".into());
        };
        let mut form = *draft;
        let Some((_, value)) = form.fields.get_mut(form.native_cursor) else {
            self.popup = Some(Popup::TrimFinish {
                draft: Box::new(form),
                page,
            });
            return Err("This form no longer contains the chosen catalog field".into());
        };
        *value = id;
        form.active = None;
        form.preview = false;
        self.popup = Some(Popup::AuthoringForm(Box::new(form)));
        Ok(())
    }
    fn cycle_wiring_field(&mut self, index: usize) -> Result<(), String> {
        if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
            wiring::cycle(
                self.document.as_ref().ok_or("Open a project")?,
                draft,
                index,
            )?;
        }
        Ok(())
    }

    fn edit_native_list(&mut self, operation: &str) -> Result<(), String> {
        let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
            return Err("Open the actor form first.".into());
        };
        creatures::edit_list(
            self.document.as_ref().ok_or("Open a project")?,
            draft,
            operation,
        )
    }

    fn select_authoring_field(&mut self, index: usize) -> Result<(), String> {
        if matches!(&self.popup, Some(Popup::AuthoringForm(draft)) if draft.preview) {
            return Err("Choose Edit fields to change the preview.".into());
        }
        let catalog_picker = matches!(&self.popup, Some(Popup::AuthoringForm(draft))
            if draft.fields.get(index).is_some_and(|(field, _)| fields::catalog_kind(field).is_some()));
        if catalog_picker {
            if let Some(Popup::AuthoringForm(mut draft)) = self.popup.take() {
                draft.native_cursor = index;
                draft.active = None;
                draft.preview = false;
                self.browser.reset_picker();
                self.popup = Some(Popup::TrimFinish { draft, page: 0 });
            }
            return Ok(());
        }
        if let Some(Popup::AuthoringForm(draft)) = &mut self.popup
            && let Some(doc) = &self.document
            && elevators::choose(doc, draft, index)?
        {
            return Ok(());
        }
        if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
            draft.native_cursor = index;
            if routes::choose(
                self.document.as_ref().ok_or("Open a project")?.level(),
                draft,
                index,
                &self.viewport,
                &self.catalog,
            )? {
                return Ok(());
            }
            if creatures::choose(
                self.document.as_ref().ok_or("Open a project")?,
                draft,
                index,
            )? {
                return Ok(());
            }
            if let Some((field, value)) = draft.fields.get_mut(index)
                && let Kind::Choice { options, fallback } = field.kind
            {
                let next = options
                    .iter()
                    .position(|option| *option == value.as_str())
                    .map_or(0, |current| current.saturating_add(1));
                value.clear();
                if let Some(option) = options
                    .get(next)
                    .or_else(|| options.first().filter(|_| fallback.is_empty()))
                {
                    value.push_str(option);
                }
                draft.active = None;
            } else if let Some((field, value)) = draft.fields.get_mut(index)
                && matches!(field.kind, Kind::Bool)
            {
                *value = if value == "true" { "false" } else { "true" }.into();
                draft.active = None;
            } else {
                draft.active = Some(index);
            }
            draft.preview = false;
        }
        Ok(())
    }
    pub(super) fn discard_authoring_preview(&mut self) {
        let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
            return;
        };
        if !draft.preview {
            return;
        }
        let route = draft.tool == Tool::Route;
        if draft.tool == Tool::WallSegment {
            self.viewport.highlight(None, &[]);
        }
        if draft.tool == Tool::Room || draft.circulation.take().is_some() {
            self.viewport.end_room_preview(true);
        }
        self.viewport
            .set_environment_preview(draft.environment_before);
        draft.preview = false;
        draft.prepared = None;
        draft.frost_view = None;
        draft.active = None;
        if let Some(doc) = &self.document {
            self.viewport.rebuild(doc.level());
        }
        if route {
            self.refresh_navigation_guides();
        }
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only form text and keyboard input is consumed."
    )]
    pub(super) fn authoring_event(&mut self, event: &sdl3::event::Event) -> bool {
        use sdl3::{
            event::Event,
            keyboard::{Keycode, Mod},
        };
        let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
            return false;
        };
        let Some(index) = draft.active else {
            return false;
        };
        let Some((_, value)) = draft.fields.get_mut(index) else {
            return false;
        };
        match event {
            Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } => {
                if value.len().saturating_add(text.len()) <= 256 {
                    value.push_str(text);
                    draft.issue = None;
                }
            }
            Event::KeyDown {
                keycode: Some(Keycode::A),
                keymod,
                timestamp: _,
                window_id: _,
                scancode: _,
                repeat: _,
                which: _,
                raw: _,
            } if keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD | Mod::LGUIMOD | Mod::RGUIMOD) => {
                value.clear();
                draft.issue = None;
            }
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                repeat: _,
                which: _,
                raw: _,
            } => {
                let _removed = value.pop();
                draft.issue = None;
            }
            Event::KeyDown {
                keycode: Some(Keycode::Return | Keycode::Tab),
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                repeat: _,
                which: _,
                raw: _,
            } => draft.active = None,
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                repeat: _,
                which: _,
                raw: _,
            } => self.close_popup(),
            Event::MouseButtonUp {
                timestamp: _,
                window_id: _,
                which: _,
                mouse_btn: _,
                clicks: _,
                x: _,
                y: _,
            } => return false,
            _ => {}
        }
        true
    }
}

fn route_fields(record: Option<&Value>) -> Vec<Field> {
    let mut fields = Tool::Route.fields();
    if let Some(steps) = record
        .and_then(|r| r.get("steps"))
        .and_then(Value::as_array)
    {
        for (index, step) in steps.iter().enumerate() {
            let definitions = match step.get("step").and_then(Value::as_str) {
                Some("move_to") => vec![
                    number("/x", "Move X", "0"),
                    number("/z", "Move Z", "0"),
                    number("/speed", "Speed m/s", "0.5"),
                ],
                Some("wait") => vec![number("/seconds", "Wait seconds", "1")],
                Some("face") => vec![number("/yaw_degrees", "Face degrees", "0")],
                Some("play") => vec![
                    text("/clip", "Pose clip / cycle >", ""),
                    number("/seconds", "Pose seconds", "1"),
                    flag("/loop", "Loop pose", "false"),
                ],
                _ => Vec::new(),
            };
            for mut field in definitions {
                field.path = Cow::Owned(format!("/steps/{index}{}", field.path));
                fields.push(field);
            }
        }
    }
    fields
}

fn route_preview(level: &crate::engine::level::LevelDef, id: &str) -> Vec<glam::Vec3> {
    let routes = crate::engine::entity::EntityRoutes::from_level(level);
    let Some(route) = routes.get(id) else {
        return Vec::new();
    };
    let floor = crate::engine::level::WalkableFloor::from_level(level);
    let mut path = vec![route.spawn_position];
    let mut position = route.spawn_position;
    for step in route.steps.iter() {
        if let crate::engine::level::RouteStepDef::MoveTo { x, z, speed: _ } = step {
            let start = position;
            for sample in 1_u16..=128 {
                let fraction = f32::from(sample) / 128.0;
                let sx = (*x - start.x).mul_add(fraction, start.x);
                let sz = (*z - start.z).mul_add(fraction, start.z);
                let Some(height) = floor.walk_height_near(sx, sz, position.y, route.step_height)
                else {
                    break;
                };
                position = glam::Vec3::new(sx, height, sz);
                path.push(position);
            }
        }
    }
    path
}

fn ceiling_fields() -> Vec<Field> {
    vec![
        options(
            "/ceiling/kind",
            "Ceiling profile",
            &["flat", "gable", "open"],
            "flat",
        ),
        number("/acoustics/wet", "Room reflections 0..0.5", "0.18"),
        number("/acoustics/decay_scale", "Decay multiplier 0.25..2", "1"),
        choice("/ambience", "Room ambience", &["quiet_air"], "Automatic"),
        choice("/music", "Music", &["pool_spa_01"], "Off"),
        number("/height", "Eave height m", "4"),
        options("/ceiling/ridge", "Gable ridge axis", &["x", "z"], "x"),
        number("/ceiling/ridge_rise", "Gable rise above eaves m", "1"),
        number("/ceiling_tile_origin/0", "Grid origin X m / inherit", ""),
        number("/ceiling_tile_origin/1", "Grid origin Z m / inherit", ""),
        number(
            "/ceiling_tile_rotation_degrees",
            "Grid yaw degrees / inherit",
            "",
        ),
        text("/ceiling_material", "Ceiling finish / inherit", ""),
        number("/ceiling_shine", "Ceiling shine 0..1", ""),
    ]
}
fn rail_fields() -> Vec<Field> {
    vec![
        number("/x", "Start X", "0"),
        number("/z", "Start Z", "0"),
        number("/y", "World base Y / auto", ""),
        number("/length", "Length m", "3"),
        number("/rotation_degrees", "Yaw degrees", "0"),
        number("/rise", "Rise m / follow surface", ""),
        number("/height", "Height m", "1"),
        number("/post_spacing", "Post spacing m", "1.2"),
        text("/material", "Rail material", ""),
        text("/post_material", "Post material", ""),
        text("/glass", "Glass infill / blank = open railing", ""),
        number("/shine", "Rail shine 0..1", ""),
        number("/post_shine", "Post shine 0..1", ""),
    ]
}
fn room_fields() -> Vec<Field> {
    vec![
        number("/x", "West X", "0"),
        number("/z", "North Z", "0"),
        number("/width", "Width m", "4"),
        number("/depth", "Depth m", "4"),
        number("/floor_y", "Floor elevation m", "0"),
        number("/height", "Room height m", "4"),
        text("/material", "Floor finish / inherit", ""),
        number("/shine", "Floor shine 0..1", ""),
    ]
}

pub(super) fn creature_tool(model: &str) -> Option<Tool> {
    match model {
        "feltling" => Some(Tool::Feltling),
        "tall-guest" => Some(Tool::TallGuest),
        _ => None,
    }
}

fn wall_fields(record: Option<&Value>) -> Vec<Field> {
    let mut fields = vec![
        number("/x", "West X / minimum corner", "1"),
        number("/z", "North Z / minimum corner", "1"),
        number("/width", "X extent m", "4"),
        number("/depth", "Z extent m", "0.2"),
        number("/y", "World base Y", "0"),
        number("/height", "Height / blank = ceiling", ""),
        text("/material", "Wall finish / inherit", ""),
        number("/shine", "Wall shine 0..1 / inherit", ""),
    ];
    // Only the two length faces can carry independent finishes. End faces
    // always use the wall body material. Author the other axis after resizing.
    let depth = record.and_then(|v| v.get("depth")).and_then(Value::as_f64);
    let width = record.and_then(|v| v.get("width")).and_then(Value::as_f64);
    if width.zip(depth).is_some_and(|(x, z)| z > x) {
        fields.extend([
            text("/faces/west", "West finish / wall", ""),
            number("/face_shine/west", "West shine / wall", ""),
            text("/faces/east", "East finish / wall", ""),
            number("/face_shine/east", "East shine / wall", ""),
        ]);
    } else {
        fields.extend([
            text("/faces/north", "North finish / wall", ""),
            number("/face_shine/north", "North shine / wall", ""),
            text("/faces/south", "South finish / wall", ""),
            number("/face_shine/south", "South shine / wall", ""),
        ]);
    }
    fields
}

fn celestial_field(
    light: &crate::engine::level::GlobalIlluminatorDef,
    path: &str,
) -> Option<Value> {
    // Existing sparse sources use the engine defaults, independent of the new Moon preset.
    let [red, green, blue] = light.color;
    match path {
        "/kind" => Some(serde_json::json!(light.kind)),
        "/intensity" => Some(Value::from(light.intensity)),
        "/color/0" => Some(Value::from(red)),
        "/color/1" => Some(Value::from(green)),
        "/color/2" => Some(Value::from(blue)),
        "/azimuth_degrees" => Some(Value::from(light.celestial_angles()[0])),
        "/elevation_degrees" => Some(Value::from(light.celestial_angles()[1])),
        "/show_disc" => Some(Value::Bool(light.visual.is_some())),
        _ => None,
    }
}

fn route_header_fields() -> Vec<Field> {
    vec![
        text("/id", "Actor or spawn point >", ""),
        flag("/loop", "Loop", "false"),
    ]
}

fn shaft_fields() -> Vec<Field> {
    vec![
        number("/lower", "Lower Room number", "1"),
        number("/upper", "Upper Room number", "2"),
        number("/x", "Shaft minimum X", "2"),
        number("/z", "Shaft minimum Z", "2"),
        number("/width", "Shaft width m", "3"),
        number("/depth", "Shaft depth m", "6"),
    ]
}

fn light_fields() -> Vec<Field> {
    let mut fields = vec![
        number("/x", "X / world metres", "2"),
        number("/z", "Z / world metres", "2"),
        number("/y", "World Y / required on walls", ""),
        text(
            "/fixture",
            "Fixture / catalog ID",
            super::document::DEFAULT_FIXTURE,
        ),
        options("/mount", "Fixture mount", &["ceiling", "wall"], "ceiling"),
        number("/brightness", "Light power / default 1", ""),
        number("/range", "Range m / fixture default", ""),
        number("/rotation_degrees", "Yaw degrees", "0"),
        options("/align", "Ceiling alignment", &["grid", "none"], "grid"),
        number("/emission", "Face glow / follow power", ""),
        choice(
            "/falloff",
            "Falloff",
            &["smooth", "linear", "constant"],
            "Fixture default",
        ),
        flag("/enabled", "Light enabled", "true"),
    ];
    fields.extend(colour_fields());
    fields.extend([
        number("/ultraviolet", "Ultraviolet strength", "0"),
        flag("/caustics", "Pool caustics / auto", ""),
        flag("/switchable", "Switchable", "false"),
        text("/switch_group", "Circuit group / independent", ""),
    ]);
    fields
}

fn stair_fields() -> Vec<Field> {
    vec![
        number("/x", "X", "0"),
        number("/z", "Z", "0"),
        number("/width", "Width m", "4"),
        number("/depth", "Depth m", "1.5"),
        number("/offset_y", "Room-relative Y", "0"),
        number("/rise", "Rise m", "1"),
        number("/steps", "Step count", "5"),
        flag("/reverse", "Ascend to minimum X/Z", "false"),
        text("/material", "Tread material", ""),
        text("/riser_material", "Riser material", ""),
        text("/side_material", "Side material", ""),
        number("/shine", "Tread shine 0..1", ""),
        number("/riser_shine", "Riser shine 0..1", ""),
        number("/side_shine", "Side shine 0..1", ""),
    ]
}
