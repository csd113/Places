//! Focused source forms: complete records are validated before admission.
mod circulation;
mod creatures;
mod details;
mod fields;
pub(super) use details::Detail;
pub(super) use fields::catalog_choices;
pub(super) mod decks;
mod elevators;
mod frosting;
mod generators;
mod routes;
mod sheets;
mod walls;
mod wiring;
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

fn form_index(
    app: &App,
    tool: Tool,
    requested: Option<usize>,
    collection: Option<&Value>,
) -> Result<usize, String> {
    Ok(if creatures::native(tool) {
        let Some(super::document::ObjectId::Prop(index)) = app.selected else {
            return Err("Select a native creature catalog prop first".into());
        };
        index
    } else if tool == Tool::Detail(Detail::Door) {
        let Some(super::document::ObjectId::Door(index)) = app.selected else {
            return Err("Select a placed door to edit its leaf and frame".into());
        };
        index
    } else if matches!(tool, Tool::Ceiling | Tool::LocalFloor) {
        let Some(super::document::ObjectId::Room(room_index)) = app.selected else {
            return Err("Select the owning room first".into());
        };
        room_index
    } else {
        requested
            .filter(|_| tool != Tool::EmptyWindow)
            .unwrap_or_else(|| collection.and_then(Value::as_array).map_or(0, Vec::len))
    })
}

pub(super) struct Draft {
    owner: Option<usize>,
    wall: Option<super::document::ObjectId>,
    pub tool: Tool,
    native_cursor: usize,
    native_group: &'static str,
    index: usize,
    fields: Vec<(Field, String)>,
    initial: std::collections::BTreeMap<Cow<'static, str>, String>,
    active: Option<usize>,
    issue: Option<(String, Option<usize>)>,
    page: usize,
    preview: bool,
    prepared: Option<Box<super::document::PreparedEdit>>,
    circulation: Option<circulation::Review>,
    frost_view: Option<Box<crate::engine::level::LevelDef>>,
    frosting: Option<crate::engine::level::GlassFrosting>,
    frost_drag: Option<frosting::Drag>,
    slice_z: bool,
    pub(super) environment_before: bool,
    expected: super::document::EditRevision,
    target: Option<super::document::ObjectHandle>,
    original: Option<Value>,
}
impl Draft {
    fn new(app: &App, tool: Tool, requested: Option<usize>) -> Result<Self, String> {
        let doc = app.document.as_ref().ok_or("Open a project first")?;
        let owner = generators::owner(app, tool)?;
        let (index, mut original) = Self::original(app, tool, owner, requested)?;
        let wall = matches!(tool, Tool::WallSegment | Tool::WallTrim)
            .then(|| walls::id(doc.level(), index));
        generators::initialize(app, tool, owner, &mut original)?;
        creatures::initialize(app, tool, &mut original)?;
        if tool == Tool::Route && original.is_none() {
            original = Some(routes::start(app, doc.level())?);
        }
        if matches!(tool, Tool::Column | Tool::Pillar | Tool::ArcWall) && original.is_none() {
            let [x, _, z] = app.viewport.target();
            original = Some(serde_json::json!({"x":x,"z":z}));
        }
        if tool == Tool::WallTrim && original.is_none() {
            return Err("Select a wall before opening Automatic trim".into());
        }
        if tool == Tool::Elevator && original.is_none() {
            original = Some(elevators::new_record(app));
        }
        let source = doc
            .level()
            .global_illuminators
            .get(index)
            .filter(|_| tool == Tool::Sun);
        let mut fields = Vec::new();
        for field in form_fields(tool, original.as_ref()) {
            let derived = source.and_then(|light| celestial_field(light, &field.path));
            let source_value = if tool == Tool::LocalFloor && field.path.as_ref() == "/offset_y" {
                None
            } else {
                original
                    .as_ref()
                    .and_then(|record| record.pointer(&field.path))
                    .filter(|v| !v.is_null())
            };
            let content = derived
                .as_ref()
                .or(source_value)
                .map_or_else(|| field.default.into(), fields::display);
            let field_content =
                if tool == Tool::WallTrim && field.path.as_ref() == "/wall_selection" {
                    index.saturating_add(1).to_string()
                } else {
                    content
                };
            fields.push((field, field_content));
        }
        if tool == Tool::Connection {
            wiring::add_latches(&mut fields, doc.level(), original.as_ref());
        }
        Ok(Self {
            owner,
            wall,
            tool,
            native_cursor: 0,
            native_group: "patrol",
            index,
            initial: fields
                .iter()
                .map(|(field, value)| (field.path.clone(), value.clone()))
                .collect(),
            fields,
            active: None,
            issue: None,
            page: 0,
            preview: false,
            prepared: None,
            circulation: None,
            frost_view: None,
            frosting: frosting::initial(doc, tool, owner, index),
            frost_drag: None,
            slice_z: false,
            environment_before: match &app.popup {
                Some(Popup::AuthoringForm(existing)) => existing.environment_before,
                _ => app.viewport.environment_preview(),
            },
            expected: doc.revision(),
            target: Self::live_handle(doc, tool, owner, index, original.as_ref()),
            original,
        })
    }
    fn original(
        app: &App,
        tool: Tool,
        owner: Option<usize>,
        requested: Option<usize>,
    ) -> Result<(usize, Option<Value>), String> {
        let doc = app.document.as_ref().ok_or("Open a project first")?;
        if matches!(tool, Tool::WallSegment | Tool::WallTrim) {
            return walls::source(app, doc, tool, requested);
        }
        let links = (tool == Tool::Connection).then(|| wiring::records(doc));
        let collection = links
            .as_ref()
            .or_else(|| generators::collection(doc.raw(), tool, owner));
        let index = form_index(app, tool, requested, collection)?;
        let original = if tool.singleton() {
            collection.filter(|value| !value.is_null())
        } else {
            collection.and_then(|values| values.get(index))
        }
        .filter(|_| tool != Tool::Shaft)
        .cloned();
        if original
            .as_ref()
            .is_some_and(|record| !generators::admits(tool, record))
        {
            return Err("This record is controlled by a different construction tool".into());
        }
        Ok((index, original))
    }

    const fn scene_target(&self) -> Option<super::document::ObjectId> {
        use super::document::ObjectId;
        let index = self.index;
        match self.tool {
            Tool::Room => Some(ObjectId::Room(index)),
            Tool::Wall => Some(ObjectId::Wall(index)),
            Tool::WallSegment => self.wall,
            Tool::Column => Some(ObjectId::Column(index)),
            Tool::Pillar => Some(ObjectId::Pillar(index)),
            Tool::ArcWall => Some(ObjectId::ArcWall(index)),
            Tool::Light => Some(ObjectId::Light(index)),
            Tool::Ramp => Some(ObjectId::Ramp(index)),
            Tool::GlobalRegion => Some(ObjectId::FloorRegion(index)),
            Tool::Detail(Detail::Decal) => Some(ObjectId::Decal(index)),
            Tool::Detail(Detail::FogRegion) => Some(ObjectId::FogRegion(index)),
            Tool::Detail(Detail::GroundFog) => Some(ObjectId::GroundFog(index)),
            Tool::Detail(_)
            | Tool::Elevator
            | Tool::Recess
            | Tool::Surround
            | Tool::Glazing
            | Tool::EmptyWindow
            | Tool::RailPath
            | Tool::Tunnel
            | Tool::WallTrim
            | Tool::Shaft
            | Tool::Stairs
            | Tool::Rail
            | Tool::Water
            | Tool::Sky
            | Tool::Weather
            | Tool::Sun
            | Tool::Ceiling
            | Tool::AcousticMaterial
            | Tool::LocalFloor
            | Tool::GlobalPatch
            | Tool::Deck
            | Tool::Connection
            | Tool::Arrival
            | Tool::Logic
            | Tool::Route
            | Tool::Feltling
            | Tool::TallGuest => None,
        }
    }

    fn adjacent_record(&self, doc: &super::document::Document, next: bool) -> usize {
        if self.tool == Tool::WallSegment {
            return if next {
                self.index.saturating_add(1).min(walls::count(doc.level()))
            } else {
                self.index.saturating_sub(1)
            };
        }
        if self.tool == Tool::Deck {
            return decks::step(doc.level(), self.index, next);
        }
        let collection =
            generators::collection(doc.raw(), self.tool, self.owner).and_then(Value::as_array);
        let maximum = if self.tool == Tool::Connection {
            wiring::records(doc).as_array().map_or(0, Vec::len)
        } else {
            collection.map_or(0, Vec::len)
        };
        if let Some(records) = collection
            && self.tool != Tool::Connection
        {
            let editable = |index| {
                records
                    .get(index)
                    .is_some_and(|record| generators::admits(self.tool, record))
            };
            return if next {
                (self.index.saturating_add(1)..maximum)
                    .find(|&index| editable(index))
                    .unwrap_or(maximum)
            } else {
                (0..self.index)
                    .rev()
                    .find(|&index| editable(index))
                    .unwrap_or(self.index)
            };
        }
        if next {
            self.index.saturating_add(1).min(maximum)
        } else {
            self.index.saturating_sub(1)
        }
    }

    fn preview_status(&self) -> String {
        if let Some(review) = &self.circulation {
            return review.status();
        }
        if self.tool == Tool::Room && self.target.is_none() {
            "Mint outline shows the new room. Apply adds the floor and ceiling. Add perimeter walls or openings next.".into()
        } else if matches!(self.tool, Tool::GlobalPatch | Tool::GlobalRegion) {
            "GLOBAL modifier preview: affects every overlapping storey. Use selected-room override for local ownership.".into()
        } else {
            "Validated preview; Apply commits, Cancel restores the scene.".into()
        }
    }

    fn check_geometry(
        &self,
        doc: &super::document::Document,
        level: &crate::engine::level::LevelDef,
    ) -> Result<(), String> {
        if self.tool == Tool::Detail(Detail::GeometryIntent) {
            let area = level
                .geometry_intent
                .get(self.index)
                .ok_or("Missing review area")?;
            let (x0, x1, z0, z1) = area.bounds();
            if ![x0, x1, z0, z1].iter().all(|v| v.is_finite()) || x0 >= x1 || z0 >= z1 {
                return Err("Use finite review bounds with a nonzero width and depth".into());
            }
        } else if self.tool == Tool::Room && self.target.is_none() {
            let room = level.rooms.get(self.index).ok_or("Room draft is missing")?;
            super::document::room_resize::check_destination(level, self.index, room)?;
        } else if self.tool == Tool::Deck {
            decks::check(level, self.index)?;
            super::railings::preserve_support(doc.level(), level)?;
        } else if self.tool == Tool::Detail(Detail::VoidBox) {
            super::railings::preserve_support(doc.level(), level)?;
        } else if matches!(self.tool, Tool::Rail | Tool::RailPath) {
            super::railings::validate_changed(level, doc.level(), self.index)?;
        } else if self.tool == Tool::EmptyWindow
            || (matches!(self.tool, Tool::Detail(Detail::Opening) | Tool::Glazing)
                && self
                    .owner
                    .and_then(|owner| level.walls.get(owner))
                    .and_then(|wall| wall.openings.get(self.index))
                    .is_some_and(|opening| opening.kind == "window"))
        {
            generators::check_empty_window(level, self.owner, self.index)?;
        }
        Ok(())
    }

    fn toggle_wall(&mut self, index: usize) {
        if self.tool != Tool::WallTrim {
            return;
        }
        if let Some((_, value)) = self
            .fields
            .iter_mut()
            .find(|(field, _)| field.path.as_ref() == "/wall_selection")
        {
            let number = index.saturating_add(1);
            let mut selected: std::collections::BTreeSet<usize> = value
                .split(',')
                .filter_map(|part| part.trim().parse().ok())
                .collect();
            if !selected.remove(&number) {
                let _inserted = selected.insert(number);
            }
            *value = selected
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(",");
            self.preview = false;
        }
    }
    fn glazing_prerequisite(&self) -> Option<&'static str> {
        (self.tool == Tool::Glazing
            && self.original.as_ref().is_some_and(|record| {
                record
                    .get("horde_entry")
                    .is_some_and(|entry| !entry.is_null())
            }))
        .then_some("Remove the designation in Zombie Horde > Windows to glaze.")
    }

    fn record(&self) -> Result<Value, String> {
        if let Some(prerequisite) = self.glazing_prerequisite() {
            return Err(prerequisite.into());
        }
        let mut record = if self.tool == Tool::EmptyWindow {
            serde_json::json!({"kind":"window"})
        } else if self.tool == Tool::LocalFloor {
            serde_json::json!({})
        } else {
            self.original
                .clone()
                .unwrap_or_else(|| serde_json::json!({}))
        };
        for (field, content) in &self.fields {
            // A batch trim edit copies the selected wall's attachment.
            // Retain its sparse overrides, including inherited dimensions.
            if self.tool == Tool::WallTrim
                && field.path.starts_with("/trim/")
                && !self.changed_field(&field.path)
            {
                continue;
            }
            if !self.write_field(field, content) {
                continue;
            }
            set_path(&mut record, &field.path, field.parse(content)?)?;
        }
        if self.tool == Tool::Logic
            && (self.target.is_none()
                || self.changed_field("/kind")
                || self.changed_field("/threshold")
                || self.changed_field("/seconds"))
        {
            wiring::normalize_node(&mut record)?;
        } else if self.tool == Tool::Connection {
            wiring::write_latches(self, &mut record)?;
        }
        if creatures::native(self.tool) {
            creatures::normalize(self.tool, &mut record)?;
        }
        if self.tool == Tool::Elevator {
            elevators::normalize(&record)?;
        }
        if self.tool == Tool::Sun {
            self.apply_celestial_fields(&mut record)?;
        }
        if self.tool == Tool::WallSegment {
            walls::resolve(self, &mut record)?;
        }
        self.finish_fields(&mut record)?;
        self.finish_trim(&mut record)?;
        self.finish_pane(&mut record)?;
        if self.tool == Tool::Recess
            && record.pointer("/surround/width").is_none()
            && let Some(object) = record.as_object_mut()
        {
            drop(object.remove("surround"));
        }
        Ok(record)
    }

    fn reset_attached_trim(&mut self, index: usize) {
        if self
            .fields
            .get(index)
            .is_some_and(|(field, _)| field.path.as_ref() == "/trim/placement")
        {
            for (field, value) in &mut self.fields {
                if field.path.starts_with("/trim/") {
                    field.default.clone_into(value);
                }
            }
        }
    }

    fn finish_trim(&self, record: &mut Value) -> Result<(), String> {
        if !matches!(
            self.tool,
            Tool::WallTrim | Tool::ArcWall | Tool::Pillar | Tool::Column
        ) || record.pointer("/trim/placement").is_some()
        {
            return Ok(());
        }
        if !self.changed_field("/trim/placement")
            && ["/trim/height", "/trim/thickness", "/trim/material"]
                .iter()
                .any(|path| self.changed_field(path))
        {
            return Err("Choose bottom, top or both before editing the attached trim.".into());
        }
        // Absent trim inherits material skirting. Explicit 'none' suppresses it.
        if self.tool == Tool::WallTrim
            || self.target.is_none()
            || self.changed_field("/trim/placement")
        {
            drop(record.as_object_mut().ok_or("Invalid trim")?.remove("trim"));
        }
        Ok(())
    }
    fn live_handle(
        doc: &super::Document,
        tool: Tool,
        owner: Option<usize>,
        index: usize,
        original: Option<&Value>,
    ) -> Option<super::document::ObjectHandle> {
        if matches!(tool, Tool::WallSegment | Tool::WallTrim) {
            doc.handle(walls::id(doc.level(), index))
        } else if tool == Tool::Connection {
            wiring::handle(doc, original)
        } else {
            doc.form_handle(tool.collection(), owner, index)
        }
    }

    fn check_target(&self, doc: &super::document::Document) -> Result<(), String> {
        let live = Self::live_handle(
            doc,
            self.tool,
            self.owner,
            self.index,
            self.original.as_ref(),
        );
        if doc.revision() != self.expected || self.target != live {
            return Err("Scene changed; reopen the authoring form".into());
        }
        Ok(())
    }
    fn candidate(
        &self,
        doc: &super::document::Document,
        catalog: &crate::engine::assets::AssetCatalog,
    ) -> Result<Value, String> {
        let mut record = self.record()?;
        if self.tool == Tool::WallSegment {
            return walls::candidate(self, doc, record);
        }
        if self.tool == Tool::Connection {
            return wiring::candidate(doc, self.original.as_ref(), Some(&record));
        }
        if self.tool == Tool::Shaft {
            super::stairs::check_numeric_shaft(doc, &record, catalog)?;
            return super::stairs::numeric_shaft_candidate(doc, &record);
        }
        if self.tool == Tool::WallTrim {
            let selection = record
                .as_object_mut()
                .ok_or("Invalid trim draft")?
                .remove("wall_selection")
                .ok_or("Choose wall numbers")?;
            let indices: std::collections::BTreeSet<usize> = selection
                .as_str()
                .ok_or("Enter comma separated wall numbers")?
                .split(',')
                .map(|part| {
                    part.trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| i.checked_sub(1))
                        .ok_or_else(|| {
                            "Use wall numbers from the scene list, for example 1,3,4".to_string()
                        })
                })
                .collect::<Result<_, _>>()?;
            let mut raw = doc.raw().clone();
            for index in indices {
                let wall =
                    super::document::objects::object_mut(&mut raw, walls::id(doc.level(), index))?;
                if let Some(trim) = record.get("trim") {
                    drop(wall.insert("trim".into(), trim.clone()));
                } else {
                    drop(wall.remove("trim"));
                }
            }
            return Ok(raw);
        }
        if self.tool == Tool::LocalFloor {
            return doc.local_floor_candidate(self.index, &record);
        }
        let mut raw = doc.raw().clone();
        if self.tool == Tool::Light {
            if let Some(original) = doc
                .raw()
                .get("ceiling_lights")
                .and_then(|lights| lights.get(self.index))
            {
                if original.get("fixture") != record.get("fixture") {
                    super::document::gameplay::pin_light_ids(&mut raw, doc.level())?;
                    let pinned = super::document::objects::object_mut(
                        &mut raw,
                        super::document::ObjectId::Light(self.index),
                    )?;
                    if let Some(id) = pinned.get("id") {
                        drop(
                            record
                                .as_object_mut()
                                .ok_or("Invalid fixture")?
                                .insert("id".into(), id.clone()),
                        );
                    }
                }
            } else {
                let id = super::document::gameplay::unique_id(&raw, "editor_light")?;
                drop(
                    record
                        .as_object_mut()
                        .ok_or("Invalid fixture")?
                        .insert("id".into(), id.into()),
                );
            }
        }
        if self.tool == Tool::Deck {
            decks::normalize(&mut record, doc.level())?;
        }
        if self.tool == Tool::Elevator {
            elevators::link_destinations(doc, &record, &mut raw)?;
        }
        self.pair_weather_resources(&mut raw, &record)?;
        self.store_record(&mut raw, record)?;
        if self.tool == Tool::Wall {
            return super::document::wall_edit::fit_record(doc.level(), self.index, raw);
        }
        if matches!(self.tool, Tool::Room | Tool::Ceiling) && self.index < doc.level().rooms.len() {
            doc.fit_room_record(&mut raw, self.index, Some(catalog), 0.0)?;
        }
        Ok(raw)
    }

    fn store_record(&self, raw: &mut Value, record: Value) -> Result<(), String> {
        if self.tool.singleton() {
            drop(
                raw.as_object_mut()
                    .ok_or("Invalid level")?
                    .insert(self.tool.collection().into(), record),
            );
        } else {
            let values = generators::collection_mut(raw, self.tool, self.owner)?;
            if self.index == values.len() {
                values.push(record);
            } else if self.tool == Tool::EmptyWindow {
                return Err("Reopen Add empty window to append a new opening".into());
            } else {
                *values
                    .get_mut(self.index)
                    .ok_or("Record no longer exists")? = record;
            }
        }
        Ok(())
    }
}

fn set_path(record: &mut Value, path: &str, value: Option<Value>) -> Result<(), String> {
    if value.is_none() && record.pointer(path).is_none() {
        return Ok(());
    }
    let segments: Vec<_> = path.trim_start_matches('/').split('/').collect();
    let mut target = record;
    for (index, key) in segments.iter().enumerate() {
        let last = index.saturating_add(1) == segments.len();
        if target.is_null() {
            *target = if key.parse::<usize>().is_ok() {
                serde_json::json!([])
            } else {
                serde_json::json!({})
            };
        }
        if let Ok(slot) = key.parse::<usize>() {
            let values = target.as_array_mut().ok_or("Invalid vector field")?;
            while values.len() <= slot {
                values.push(Value::Null);
            }
            if last {
                *values.get_mut(slot).ok_or("Invalid vector index")? = value.unwrap_or(Value::Null);
                return Ok(());
            }
            target = values.get_mut(slot).ok_or("Invalid vector index")?;
        } else {
            let object = target.as_object_mut().ok_or("Invalid record field")?;
            if last {
                if let Some(entry) = value {
                    drop(object.insert((*key).into(), entry));
                } else {
                    drop(object.remove(*key));
                }
                return Ok(());
            }
            let array = segments
                .get(index.saturating_add(1))
                .is_some_and(|next| next.parse::<usize>().is_ok());
            target = object.entry((*key).to_owned()).or_insert_with(|| {
                if array {
                    serde_json::json!([])
                } else {
                    serde_json::json!({})
                }
            });
        }
    }
    Ok(())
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

    fn checked_authoring_form(&mut self, apply: bool) -> Result<(), String> {
        if let Err(message) = self.apply_authoring_form(apply) {
            self.discard_authoring_preview();
            let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
                return Err(message);
            };
            if let Some(index) = draft.show_issue(message.clone()) {
                self.ui_focus = Some(ui::ControlId::popup(Action::Author(Command::Field(index))));
            }
            return Err(message);
        }
        Ok(())
    }
    fn apply_authoring_form(&mut self, apply: bool) -> Result<(), String> {
        let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
            return Ok(());
        };
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        draft.check_target(doc)?;
        let candidate = if apply
            && draft.preview
            && let Some(edit) = draft.prepared.take()
        {
            *edit
        } else {
            routes::check_actor_change(doc.level(), draft, &self.viewport, &self.catalog)?;
            let edit = doc.prepare_candidate(draft.candidate(doc, &self.catalog)?)?;
            crate::engine::project::validate_level_assets(edit.level(), &self.catalog)?;
            draft.check_geometry(doc, edit.level())?;
            draft.circulation = circulation::review(draft.tool, edit.level(), draft.index);
            edit
        };
        let level = candidate.level();
        let wall_id = walls::result_id(doc, draft, level);
        if apply {
            self.viewport
                .set_environment_preview(draft.environment_before);
            let document = self.document.as_mut().ok_or("Open a project first")?;
            if let (Some(source), Some(target)) = (draft.wall, wall_id) {
                document.commit_wall(source, target, candidate)?;
                if self.focus.isolated == Some(source) {
                    self.focus.isolated = Some(target);
                }
                self.viewport.highlight(None, &[]);
            } else {
                document.commit_candidate(candidate)?;
            }
            let circulation = draft.circulation.take();
            if draft.tool == Tool::Room || circulation.is_some() {
                self.viewport.end_room_preview(false);
            }
            if let Some(scene) = wall_id.or_else(|| draft.scene_target()) {
                self.selected = Some(scene);
            } else if draft.tool == Tool::Shaft {
                self.selected = None;
            }
            let previewed = draft.preview;
            let route = draft.tool == Tool::Route;
            self.popup = None;
            let changes = self
                .document
                .as_mut()
                .and_then(super::Document::take_changes);
            // A non-geometric command can still be returning from a preview.
            // Restore document picking even when no geometry was invalidated.
            if previewed
                && changes.as_ref().is_none_or(|change| !change.preview())
                && let Some(current) = &self.document
            {
                self.viewport.rebuild(current.level());
            }
            if let Some(committed) = &changes {
                self.apply_changes(Some(committed));
                self.status = "Authored record applied. Undo restores the entire edit.".into();
                if let Some(review) = circulation {
                    self.status = format!("Applied. {}", review.status());
                }
            } else {
                self.viewport.select(self.selected);
                self.status = "No changes to apply.".into();
            }
            if previewed && route {
                self.refresh_navigation_guides();
            }
        } else {
            if draft.tool.environment_preview() {
                self.viewport.set_environment_preview(true);
            }
            self.viewport.rebuild_draft(level);
            if let Some(target) = wall_id {
                super::construction::show_wall(&mut self.viewport, level, target, true);
            } else if let Some(review) = &draft.circulation {
                review.show(&mut self.viewport);
            } else if draft.tool == Tool::Room {
                let room = level.rooms.get(draft.index).ok_or("Missing room preview")?;
                generators::frame_room(&mut self.viewport, room);
            } else if draft.tool == Tool::Route {
                let route = level.routes.get(draft.index).ok_or("Missing actor route")?;
                let path = route_preview(level, &route.id);
                self.viewport
                    .navigation_guides(Vec::new(), &path, None, None);
            }
            draft.preview = true;
            draft.prepared = Some(Box::new(candidate));
            draft.active = None;
            self.status = draft.preview_status();
        }
        Ok(())
    }
    fn delete_authoring_record(&mut self) -> Result<(), String> {
        let Some(Popup::AuthoringForm(draft)) = &self.popup else {
            return Ok(());
        };
        if draft.tool == Tool::EmptyWindow {
            return Err("Cancel to discard the empty-window draft".into());
        }
        if draft.tool == Tool::Glazing {
            return Err("Use Remove pane here or delete the opening in Wall opening.".into());
        }
        if matches!(
            draft.tool,
            Tool::Ceiling
                | Tool::LocalFloor
                | Tool::WallTrim
                | Tool::Shaft
                | Tool::Detail(Detail::Door)
        ) {
            return Err("Use scene Delete for a room".into());
        }
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        draft.check_target(doc)?;
        if let Some(id) = draft.scene_target() {
            doc.delete(id)?;
            self.selected = doc.selection();
            if self.focus.isolated == Some(id) {
                self.focus.isolated = None;
            }
            self.popup = None;
            self.changed();
            return Ok(());
        }
        let mut raw = if draft.tool == Tool::Water {
            doc.delete_water_candidate(draft.index)?
        } else if draft.tool == Tool::Connection {
            wiring::candidate(doc, draft.original.as_ref(), None)?
        } else if draft.tool == Tool::Elevator {
            crate::editor::elevators::remove_candidate(doc, draft.index)?
        } else if draft.tool == Tool::Detail(Detail::Effect) {
            doc.delete_effect_candidate(draft.index)?
        } else {
            doc.raw().clone()
        };
        if creatures::native(draft.tool) {
            let prop = raw
                .get_mut("props")
                .and_then(|v| v.get_mut(draft.index))
                .and_then(Value::as_object_mut)
                .ok_or("Missing creature")?;
            drop(prop.remove(creatures::key(draft.tool)));
        } else if draft.tool == Tool::Surround {
            let values = generators::collection_mut(&mut raw, draft.tool, draft.owner)?;
            let opening = values
                .get_mut(draft.index)
                .and_then(Value::as_object_mut)
                .ok_or("Opening no longer exists")?;
            drop(opening.remove("surround"));
        } else if draft.tool.singleton() {
            drop(
                raw.as_object_mut()
                    .ok_or("Invalid level")?
                    .remove(draft.tool.collection()),
            );
        } else if !matches!(
            draft.tool,
            Tool::Water | Tool::Elevator | Tool::Connection | Tool::Detail(Detail::Effect)
        ) {
            let values = generators::collection_mut(&mut raw, draft.tool, draft.owner)?;
            if draft.index >= values.len() {
                return Err("No saved record to delete".into());
            }
            let removed = values.remove(draft.index);
            if matches!(draft.tool, Tool::Recess | Tool::Detail(Detail::Opening)) {
                super::document::zombie_horde::unlink_window(&mut raw, &removed);
            }
        }
        let candidate = doc.prepare_candidate(raw)?;
        if matches!(draft.tool, Tool::Deck | Tool::Detail(Detail::VoidBox)) {
            super::railings::preserve_support(doc.level(), candidate.level())?;
        }
        doc.commit_candidate(candidate)?;
        self.popup = None;
        self.changed();
        Ok(())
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

const ADJACENT_ROOM_DEPTH: f32 = 4.0;

fn room_anchor<'a>(
    app: &App,
    doc: &'a super::document::Document,
) -> Option<&'a crate::engine::level::RoomDef> {
    let Some(super::document::ObjectId::Room(slot)) = app.selected else {
        return None;
    };
    doc.level().rooms.get(slot)
}

fn default_room(app: &App, doc: &super::document::Document) -> Value {
    let anchor = room_anchor(app, doc);
    let x = anchor.map_or_else(
        || {
            doc.level()
                .rooms
                .iter()
                .map(|room| room.x + room.width)
                .fold(0.0_f32, f32::max)
        },
        |room| room.x + room.width,
    );

    serde_json::json!({"x":x,"z":anchor.map_or(0.0,|room|room.z),
                "floor_y":anchor.map_or(0.0,|room|room.floor_y),"width":ADJACENT_ROOM_DEPTH,"depth":anchor.map_or(ADJACENT_ROOM_DEPTH,|room|room.depth),
                "height":anchor.map_or(2.7,|room|room.height)})
}

fn form_fields(tool: Tool, record: Option<&Value>) -> Vec<Field> {
    if creatures::native(tool) {
        creatures::fields(tool, record)
    } else if tool == Tool::Wall {
        wall_fields(record)
    } else if tool == Tool::RailPath {
        fields::path_fields(record)
    } else if tool == Tool::Glazing {
        generators::glazing_fields(record)
    } else if tool == Tool::Elevator {
        elevators::fields(record)
    } else if tool == Tool::Route {
        route_fields(record)
    } else if tool == Tool::Water
        && record.and_then(|r| r.get("shape")).and_then(Value::as_str) == Some("circle")
    {
        water_fields("")
    } else {
        tool.fields()
    }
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
