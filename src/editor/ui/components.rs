//! Advanced capabilities use a section hub and bounded forms, leaving placement uncluttered.

mod events;
mod fields;
pub(in crate::editor) mod horde_spawns;
mod horde_windows;

use super::{ACCENT, Action, Hit, INK, MUTED, button, text};
use crate::editor::App;
use crate::editor::document::components::{Field, Kind, Target};
use crate::editor::document::{Document, ObjectId};
use crate::engine::render::Vertex;
use serde_json::Value;

pub(in crate::editor) const HORDE_ECONOMY: usize = 24;
const HORDE_SWITCHES: usize = 25;

pub(in crate::editor) fn draw(
    app: &App,
    vertices: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    page: usize,
) {
    let (section, offset) = (page % 100, page / 100);
    let title = section_title(section);
    text(vertices, title, 140.0, 73.0, ACCENT, 62);
    let Some(doc) = app.document.as_ref() else {
        return;
    };
    let id = app.selected.unwrap_or(ObjectId::Prop(0));
    section_back(vertices, hits, section);
    match section {
        0 => hub(app, vertices, hits),
        1 => states(app, vertices, hits, offset),
        2..=4 | 11 => events::draw(app, vertices, hits, section, offset),
        12 => source(app, vertices, hits, offset),
        17 | 18 => super::super::game_modes::draw(app, vertices, hits, page),
        21 => horde(app, doc, vertices, hits),
        horde_windows::PAGE => horde_windows::draw(app.selected, doc, vertices, hits, offset),
        horde_spawns::PAGE => horde_spawns::draw(doc, vertices, hits, offset),
        HORDE_ECONOMY | HORDE_SWITCHES => {
            horde_economy_pages(app, doc, vertices, hits, section, offset);
        }
        _ => {
            let object = if section == 20 {
                doc.pistol_component_object(id)
            } else {
                doc.component_object(id)
            };
            let list = component_fields(doc, id, section);
            let visible_fields: Vec<_> = list
                .into_iter()
                .filter(|field| match field.target {
                    Target::Component(kind) => has_component(object, kind),
                    Target::Physics => object.is_some_and(|record| record.get("physics").is_some()),
                    Target::Identity
                    | Target::Health
                    | Target::Tools
                    | Target::GameMode
                    | Target::ZombieHorde
                    | Target::HordeReward
                    | Target::Map
                    | Target::MapPresentation
                    | Target::Spawn
                    | Target::Defaults
                    | Target::Presentation
                    | Target::Fog
                    | Target::Object
                    | Target::Filter
                    | Target::NewState
                    | Target::State(_)
                    | Target::Light(_)
                    | Target::Binding(_)
                    | Target::Condition(_, _) => true,
                })
                .collect();
            form(app, vertices, hits, &visible_fields, section, offset);
            pistol_navigation(vertices, hits, section, id, object);
            health_navigation(app, vertices, hits, section);
            if section == 6 && matches!(id, ObjectId::Prop(_)) {
                button(
                    vertices,
                    hits,
                    [200.0, 83.0, 180.0, 10.0],
                    "Use fitted catalog fixed shape",
                    Action::CatalogFixedShape,
                    true,
                );
            }
            if section == 5 && matches!(id, ObjectId::Prop(_)) {
                button(
                    vertices,
                    hits,
                    [263.0, 83.0, 117.0, 10.0],
                    "Attached sources >",
                    Action::Components(12),
                    true,
                );
            }
        }
    }
    button(
        vertices,
        hits,
        [330.0, 196.0, 50.0, 11.0],
        "Close",
        Action::ClosePopup,
        true,
    );
}

fn component_fields(doc: &Document, id: ObjectId, section: usize) -> Vec<Field> {
    match section {
        5 => fields::lighting(if let ObjectId::Light(index) = id {
            doc.level().ceiling_lights.get(index)
        } else {
            None
        }),
        6 => fields::physics(),
        7 => fields::ai(),
        8 => identity_fields(doc, id),
        9 => fields::audio(),
        10 => fields::map(),
        13 => fields::carry(),
        14 => fields::health(),
        15 => fields::entity_health(),
        16 => fields::tools(),
        19 => fields::mode(),
        20 => fields::npc_pistol(),
        _ => Vec::new(),
    }
}

fn pistol_navigation(
    vertices: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    section: usize,
    id: ObjectId,
    object: Option<&Value>,
) {
    if section != 20 {
        return;
    }
    let present = has_component(object, "npc_pistol");
    button(
        vertices,
        hits,
        [263.0, 83.0, 117.0, 10.0],
        if present {
            "Remove pistol"
        } else {
            "Give pistol"
        },
        if present {
            Action::ComponentRemove("npc_pistol")
        } else {
            Action::ComponentAdd("npc_pistol")
        },
        matches!(id, ObjectId::Prop(_) | ObjectId::SpawnPoint(_)),
    );
}

fn section_back(vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>, section: usize) {
    if section != 0 {
        let (label, parent) = match section {
            14 | 16 | 18 | 19 | 21 => ("< Modes", 17),
            horde_windows::PAGE | horde_spawns::PAGE | HORDE_ECONOMY => ("< Horde", 21),
            HORDE_SWITCHES => ("< Economy", HORDE_ECONOMY),
            _ => ("< Sections", 0),
        };
        button(
            vertices,
            hits,
            [140.0, 83.0, 55.0, 10.0],
            label,
            Action::Components(parent),
            true,
        );
    }
}

fn identity_fields(doc: &Document, id: ObjectId) -> Vec<Field> {
    let mut fields = fields::identity();
    if matches!(id, ObjectId::Door(_)) && crate::engine::level::zombie_horde::enabled(doc.level()) {
        fields.insert(
            1,
            Field::new(
                Target::Object,
                "horde_price",
                "Horde door price (0 disables)",
                Kind::WholeNumber,
                "0",
            ),
        );
    }
    fields
}

fn wave_fields(app: &App, doc: &Document, vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    let rules = doc
        .level()
        .game_mode
        .as_ref()
        .and_then(|mode| mode.zombie_horde);
    let alternating = rules.is_some_and(|mode| mode.alternating_waves);
    let delay = rules
        .and_then(|mode| mode.round_delay_seconds)
        .unwrap_or(1.25);
    let delay_field = Field::new(
        Target::ZombieHorde,
        "round_delay_seconds",
        "Seconds between rounds",
        Kind::Number,
        "1.25",
    );
    button(
        vertices,
        hits,
        [252.0, 97.0, 128.0, 11.0],
        &format!("{}: {delay}", delay_field.label),
        Action::ComponentField(delay_field),
        true,
    );
    for (row, field) in fields::horde()
        .into_iter()
        .filter(|field| {
            !alternating
                || matches!(
                    field.key,
                    "zombies_per_round" | "initial_speed_mps" | "initial_health_hp"
                )
        })
        .enumerate()
    {
        let width = if row == 0 { 110.0 } else { 240.0 };
        field_row(app, vertices, hits, field, row, 97.0, width);
    }
    if alternating {
        text(
            vertices,
            "Even rounds add 1/4 heart. Odd rounds after 1 add one zombie.",
            140.0,
            142.0,
            MUTED,
            68,
        );
        text(
            vertices,
            "Speed gains 4% of base every two rounds up to double.",
            140.0,
            155.0,
            MUTED,
            68,
        );
    }
    field_row(
        app,
        vertices,
        hits,
        Field::new(
            Target::ZombieHorde,
            "alternating_waves",
            "Alternating waves",
            Kind::Bool,
            "false",
        ),
        0,
        186.0,
        93.0,
    );
}

fn horde(app: &App, doc: &Document, vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    let enabled = crate::engine::level::zombie_horde::enabled(doc.level());
    button(
        vertices,
        hits,
        [199.0, 83.0, 61.0, 10.0],
        "Windows >",
        Action::Components(horde_windows::PAGE),
        true,
    );
    button(
        vertices,
        hits,
        [313.0, 187.0, 67.0, 8.0],
        "Spawns >",
        Action::Components(horde_spawns::PAGE),
        enabled || !doc.level().zombie_horde_spawns.is_empty(),
    );
    button(
        vertices,
        hits,
        [263.0, 83.0, 117.0, 10.0],
        if enabled {
            "Disable Zombie Horde"
        } else {
            "Enable Zombie Horde"
        },
        Action::SetZombieHorde(!enabled),
        true,
    );
    if enabled {
        wave_fields(app, doc, vertices, hits);
        button(
            vertices,
            hits,
            [236.0, 187.0, 73.0, 8.0],
            "Economy >",
            Action::Components(HORDE_ECONOMY),
            true,
        );
        text(
            vertices,
            if doc.level().health.enabled {
                "Undo restores rules after disabling."
            } else {
                "Enable health in Game Modes > Health to play."
            },
            140.0,
            199.0,
            MUTED,
            62,
        );
    } else {
        text(
            vertices,
            "Enabling starts with default round rules.",
            140.0,
            104.0,
            MUTED,
            62,
        );
    }
}

fn horde_economy_pages(
    app: &App,
    doc: &Document,
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    section: usize,
    offset: usize,
) {
    if crate::engine::level::zombie_horde::enabled(doc.level()) {
        if section == HORDE_ECONOMY {
            horde_economy(app, doc, v, hits);
        } else {
            horde_switches(app, doc, v, hits, offset);
        }
    }
}

fn horde_economy(app: &App, doc: &Document, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    use crate::engine::level::zombie_horde::{Reward, reward_switch_target};

    field_row(app, v, hits, fields::horde_kill_points(), 0, 97.0, 240.0);
    button(
        v,
        hits,
        [294.0, 83.0, 86.0, 10.0],
        "Add wall switch",
        Action::AddHordeRewardSwitch,
        true,
    );
    button(
        v,
        hits,
        [199.0, 83.0, 90.0, 10.0],
        "Choose switch >",
        Action::Components(HORDE_SWITCHES),
        true,
    );
    let Some((index, prop)) = app.selected.and_then(|selected| {
        let ObjectId::Prop(index) = selected else {
            return None;
        };
        if !app.editable(selected) {
            return None;
        }
        doc.level()
            .props
            .get(index)
            .filter(|prop| reward_switch_target(prop))
            .map(|prop| (index, prop))
    }) else {
        text(
            v,
            "Choose an existing wall switch or add one.",
            140.0,
            116.0,
            MUTED,
            64,
        );
        return;
    };
    let id = prop.id.as_deref().unwrap_or("Wall switch");
    text(
        v,
        &format!("Selected switch {} | {id}", index.saturating_add(1)),
        140.0,
        113.0,
        INK,
        65,
    );
    let selected = prop.horde_reward.map(|switch| switch.reward);
    for (x, reward) in [
        (140.0, Reward::Ammo),
        (220.0, Reward::Healing),
        (300.0, Reward::Robot),
    ] {
        let label = if selected == Some(reward) {
            format!("[{}]", reward.name())
        } else {
            reward.name().into()
        };
        button(
            v,
            hits,
            [x, 128.0, 78.0, 12.0],
            &label,
            Action::SetHordeReward(Some(reward)),
            selected != Some(reward),
        );
    }
    if selected.is_some() {
        field_row(app, v, hits, fields::horde_reward_price(), 0, 144.0, 240.0);
        button(
            v,
            hits,
            [140.0, 161.0, 112.0, 12.0],
            "Remove reward",
            Action::SetHordeReward(None),
            true,
        );
    }
}

fn horde_switches(
    app: &App,
    doc: &Document,
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    offset: usize,
) {
    const PER_PAGE: usize = 5;
    let eligible = doc
        .level()
        .props
        .iter()
        .enumerate()
        .filter(|(index, prop)| {
            app.editable(ObjectId::Prop(*index))
                && crate::engine::level::zombie_horde::reward_switch_target(prop)
        });
    let count = eligible.clone().count();
    if count == 0 {
        text(
            v,
            "Add a wall switch from Economy.",
            140.0,
            103.0,
            MUTED,
            64,
        );
        return;
    }
    let pages = count.div_ceil(PER_PAGE);
    let page = offset.min(pages.saturating_sub(1));
    for ((index, prop), y) in eligible
        .skip(page.saturating_mul(PER_PAGE))
        .take(PER_PAGE)
        .zip([97.0, 113.0, 129.0, 145.0, 161.0])
    {
        let reward = prop
            .horde_reward
            .map_or("No reward", |switch| switch.reward.name());
        let id = prop.id.as_deref().unwrap_or("Wall switch");
        button(
            v,
            hits,
            [140.0, y, 240.0, 13.0],
            &format!("{} | {reward} | {id}", index.saturating_add(1)),
            Action::SelectHordeRewardSwitch(index),
            true,
        );
    }
    pagination(v, hits, HORDE_SWITCHES, page, pages);
}

fn health_navigation(app: &App, vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>, section: usize) {
    if section == 10 {
        button(
            vertices,
            hits,
            [200.0, 83.0, 60.0, 10.0],
            "Tools >",
            Action::Components(16),
            true,
        );
    }
    if section == 15 {
        let exists = app
            .document
            .as_ref()
            .zip(app.selected)
            .is_some_and(|(doc, id)| has_component(doc.component_object(id), "health"));
        button(
            vertices,
            hits,
            [263.0, 83.0, 117.0, 10.0],
            if exists {
                "Use default health"
            } else {
                "Customize health"
            },
            if exists {
                Action::ComponentRemove("health")
            } else {
                Action::ComponentAdd("health")
            },
            true,
        );
    }
    if section == 19 {
        text(
            vertices,
            "Normal: 3.75 m/s. Crouching uses one third.",
            140.0,
            135.0,
            MUTED,
            68,
        );
        text(
            vertices,
            "This map overrides the player's default speed.",
            140.0,
            148.0,
            MUTED,
            68,
        );
        text(
            vertices,
            "Rename before saving to make a different preset.",
            140.0,
            161.0,
            MUTED,
            68,
        );
    }
    if section == 14 {
        text(
            vertices,
            "1 HP = half a heart. Recovery options can be combined.",
            140.0,
            174.0,
            MUTED,
            68,
        );
    }
    if section == 10 {
        map_settings_help(vertices, hits);
    }
}

fn map_settings_help(vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    button(
        vertices,
        hits,
        [263.0, 83.0, 117.0, 10.0],
        "Player health >",
        Action::Components(14),
        true,
    );
    text(
        vertices,
        "Unlocked uses each player's saved setting; a lock only overrides it while this map is loaded.",
        140.0,
        174.0,
        MUTED,
        68,
    );
}

const fn section_title(section: usize) -> &'static str {
    match section {
        1 => "TYPED STATE",
        2 => "EVENTS",
        3 => "EVENT CONDITIONS",
        4 => "EVENT ACTIONS",
        5 => "LIGHT CONTROLLER",
        6 => "PHYSICS DETAILS",
        7 => "AI AND BEAM RESPONSE",
        8 => "IDENTITY / INTERACTION",
        9 => "ATTACHED AUDIO",
        10 => "MAP SETTINGS",
        17 => "GAME MODES",
        18 => "SAVED GAME MODES",
        19 => "MODE NAME AND MOVEMENT",
        20 => "NPC PISTOL",
        21 => "ZOMBIE HORDE",
        horde_windows::PAGE => "HORDE WINDOW ENTRIES",
        horde_spawns::PAGE => "HORDE SPAWNS",
        HORDE_ECONOMY => "HORDE ECONOMY",
        HORDE_SWITCHES => "HORDE WALL SWITCHES",
        11 => "CHOOSE STATE CONDITION",
        12 => "ATTACHED SOURCE",
        13 => "NPC ITEM HANDOFF",
        14 => "PLAYER HEALTH / MAP RULES",
        15 => "ENTITY HEALTH",
        16 => "MAP TOOL INVENTORY",
        _ => "CAPABILITIES",
    }
}

fn hub(app: &App, vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    let supported = matches!(
        app.selected,
        Some(
            ObjectId::Prop(_)
                | ObjectId::Door(_)
                | ObjectId::Trigger(_)
                | ObjectId::Light(_)
                | ObjectId::Audio(_)
        )
    );
    for (index, (label, page)) in [
        ("Identity / interaction", 8),
        ("Typed state", 1),
        ("Events / scripts", 2),
        ("Light controller", 5),
        ("Physics details", 6),
        ("AI / beam response", 7),
        ("Attached audio", 9),
        ("Map settings", 10),
        ("Game Modes", 17),
        ("NPC item handoff", 13),
        ("Entity health", 15),
        ("NPC pistol", 20),
    ]
    .into_iter()
    .enumerate()
    {
        let row = u16::try_from(index / 2).unwrap_or(0);
        button(
            vertices,
            hits,
            [
                if index % 2 == 0 { 140.0 } else { 263.0 },
                f32::from(row).mul_add(14.0, 88.0),
                117.0,
                12.0,
            ],
            label,
            Action::Components(page),
            matches!(page, 10 | 17)
                || (supported
                    && match page {
                        1 | 9 => {
                            matches!(app.selected, Some(ObjectId::Prop(_) | ObjectId::Door(_)))
                        }
                        5 => matches!(app.selected, Some(ObjectId::Prop(_) | ObjectId::Light(_))),
                        6 | 7 | 13 | 15 | 20 => matches!(app.selected, Some(ObjectId::Prop(_))),
                        _ => true,
                    }),
        );
    }
    native_creature_button(app, vertices, hits);
    if let Some((doc, id)) = app.document.as_ref().zip(app.selected) {
        let object = doc.component_object(id);
        if matches!(id, ObjectId::Prop(_) | ObjectId::Door(_)) {
            for (index, (kind, label)) in [
                ("interactable", "Interaction"),
                ("light", "Light"),
                ("light_response", "Beam"),
                ("audio", "Audio"),
                ("carry", "Carry"),
            ]
            .into_iter()
            .enumerate()
            {
                let exists = has_component(object, kind);
                button(
                    vertices,
                    hits,
                    [
                        f32::from(u16::try_from(index).unwrap_or(0)).mul_add(48.0, 140.0),
                        176.0,
                        45.0,
                        11.0,
                    ],
                    &format!("{} {label}", if exists { "-" } else { "+" }),
                    if exists {
                        Action::ComponentRemove(kind)
                    } else {
                        Action::ComponentAdd(kind)
                    },
                    true,
                );
            }
        }
    }
    text(
        vertices,
        "Add/remove validates dependent events before changing source.",
        140.0,
        192.0,
        MUTED,
        68,
    );
}

fn has_component(record: Option<&Value>, kind: &str) -> bool {
    record
        .and_then(|object| object.get("components"))
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry.get("component").and_then(Value::as_str) == Some(kind))
        })
}

fn form(
    app: &App,
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    fields: &[Field],
    section: usize,
    offset: usize,
) {
    for (row, field) in fields
        .iter()
        .skip(offset.saturating_mul(6))
        .take(6)
        .enumerate()
    {
        field_row(app, v, hits, *field, row, 97.0, 240.0);
    }
    if fields.len() > 6 {
        pagination(v, hits, section, offset, fields.len().div_ceil(6));
    }
}

pub(super) fn field_row(
    app: &App,
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    field: Field,
    row: usize,
    start: f32,
    width: f32,
) {
    let y = f32::from(u16::try_from(row).unwrap_or(0)).mul_add(13.0, start);
    field_button(app, v, hits, field, [140.0, y, width, 11.0]);
}

fn field_button(
    app: &App,
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    field: Field,
    bounds: [f32; 4],
) {
    let Some(doc) = app.document.as_ref() else {
        return;
    };
    let id = app.selected.unwrap_or(ObjectId::Prop(0));
    let value = if field.target == Target::Binding(app.selected_binding())
        && field.key == "on"
        && app.selected_binding() >= doc.binding_count(id)
    {
        app.selected_event().name().into()
    } else {
        doc.component_value(id, field)
    };
    let display = value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_string);
    button(
        v,
        hits,
        bounds,
        &format!("{}: {display}", field.label),
        Action::ComponentField(field),
        true,
    );
}

fn states(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>, offset: usize) {
    let Some((doc, id)) = app.document.as_ref().zip(app.selected) else {
        return;
    };
    let entries: Vec<_> = doc
        .component_object(id)
        .and_then(|object| object.get("components"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, entry)| entry.get("component").and_then(Value::as_str) == Some("state"))
        .collect();
    for (row, (index, _entry)) in entries
        .iter()
        .skip(offset.saturating_mul(3))
        .take(3)
        .enumerate()
    {
        let y = f32::from(u16::try_from(row).unwrap_or(0)).mul_add(27.0, 97.0);
        field_row(
            app,
            v,
            hits,
            Field::new(Target::State(*index), "name", "Name", Kind::Text, "\"\""),
            0,
            y,
            206.0,
        );
        let field = Field::new(
            Target::State(*index),
            "value",
            "Value",
            Kind::State,
            "false",
        );
        field_row(app, v, hits, field, 0, y + 12.0, 206.0);
        button(
            v,
            hits,
            [350.0, y, 30.0, 11.0],
            "-",
            Action::StateRemove(*index),
            true,
        );
    }
    button(
        v,
        hits,
        [263.0, 83.0, 117.0, 10.0],
        "+ Bool state",
        Action::StateAdd,
        matches!(id, ObjectId::Prop(_) | ObjectId::Door(_)),
    );
    pagination(v, hits, 1, offset, entries.len().div_ceil(3));
}

fn source(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>, index: usize) {
    let Some((doc, ObjectId::Prop(prop))) = app.document.as_ref().zip(app.selected) else {
        return;
    };
    let Some(owner) = doc.level().props.get(prop) else {
        return;
    };
    let count = owner.lights.len();
    button(
        v,
        hits,
        [200.0, 83.0, 85.0, 10.0],
        "+ Point source",
        Action::AttachedLightAdd,
        count < crate::engine::level::MAX_PROP_LIGHTS,
    );
    if let Some(light) = owner.lights.get(index) {
        for (field, bounds) in fields::source(index, light.shape) {
            field_button(app, v, hits, field, bounds);
        }
        button(
            v,
            hits,
            [289.0, 83.0, 91.0, 10.0],
            "Remove source",
            Action::AttachedLightRemove(index),
            true,
        );
    } else {
        text(
            v,
            "Add a source, or select a previous source.",
            140.0,
            110.0,
            MUTED,
            68,
        );
    }
    pagination(v, hits, 12, index, count);
}

pub(in crate::editor) fn pagination(
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    section: usize,
    offset: usize,
    count: usize,
) {
    for (x, label, next, enabled) in [
        (140.0, "< Previous", offset.saturating_sub(1), offset > 0),
        (
            205.0,
            "Next >",
            offset.saturating_add(1),
            offset.saturating_add(1) < count,
        ),
    ] {
        button(
            v,
            hits,
            [x, 182.0, 60.0, 10.0],
            label,
            Action::Components(next.saturating_mul(100).saturating_add(section)),
            enabled,
        );
    }
}

pub(in crate::editor) fn draw_text(
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    field: Field,
    value: &str,
    error: Option<&str>,
) {
    text(v, field.label, 140.0, 75.0, ACCENT, 65);
    text(v, value, 140.0, 98.0, INK, 68);
    if let Some(message) = error {
        crate::editor::operation_feedback::draw_field_error(v, message, [140.0, 115.0], 57, 4);
    } else {
        text(
            v,
            match field.kind {
                Kind::Vector => "Three numbers in brackets: [x, y, z]",
                Kind::InstanceIds => "Enter quoted NPC IDs in brackets. [] selects nobody.",
                Kind::State => "true / false / integer / decimal / quoted text",
                Kind::Text if field.target == Target::Map && field.key == "name" => {
                    "Shown in Pause. Set the Explore title in Project."
                }
                Kind::Text => "Empty clears an optional value. Cmd/Ctrl A clears.",
                Kind::WholeNumber | Kind::Number if field.target == Target::ZombieHorde => {
                    fields::horde_hint(field.key)
                }
                Kind::WholeNumber if field.target == Target::HordeReward => {
                    "Enter a price from 1 to 65535 points."
                }
                Kind::WholeNumber => "Whole HP: maximum > 0; starting health <= maximum.",
                Kind::Number | Kind::Bool | Kind::Choice(_) => {
                    "Enter a finite number. Cmd/Ctrl A clears."
                }
            },
            140.0,
            121.0,
            MUTED,
            68,
        );
    }
    text(v, "Enter applies / Esc cancels", 140.0, 154.0, MUTED, 68);
    button(
        v,
        hits,
        [140.0, 169.0, 80.0, 12.0],
        "Apply",
        Action::ComponentApply,
        true,
    );
}

fn native_creature_button(app: &App, vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    if let Some((doc, ObjectId::Prop(index))) = app.document.as_ref().zip(app.selected)
        && let Some(prop) = doc.level().props.get(index)
        && let Some(tool) = crate::editor::authoring::creature_tool(&prop.model)
    {
        button(
            vertices,
            hits,
            [263.0, 174.0, 117.0, 12.0],
            "Native creature >",
            Action::Author(crate::editor::authoring::Command::Open(tool)),
            true,
        );
    }
}
