//! Advanced capabilities use a section hub and bounded forms, leaving placement uncluttered.

pub(in crate::editor) mod choices;
mod events;
mod fields;
pub(in crate::editor) mod horde_spawns;
mod horde_windows;
pub(super) mod manage;
mod page;

pub(in crate::editor) use page::{Page, Section};

use super::{ACCENT, Action, Hit, INK, MUTED, Paint, button, text};
use crate::editor::App;
use crate::editor::document::components::{Capability, Field, Kind, Target};
use crate::editor::document::{Document, ObjectId};
use serde_json::Value;

pub(in crate::editor) fn draw(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    page: Page,
) {
    if let Some(picker) = &app.component_selection.picker {
        picker.draw(vertices, hits, page);
        return;
    }
    let Page { section, offset } = page;
    let Some(doc) = app.document.as_ref() else {
        return;
    };
    if section != Section::Trigger {
        text(vertices, section_title(section), 140.0, 73.0, ACCENT, 62);
        section_back(vertices, hits, section);
    }
    match section {
        Section::Hub => hub(app, vertices, hits),
        Section::Manage => manage::list(app, vertices, hits, offset),
        Section::Component(kind) => manage::details(app, vertices, hits, kind, offset),
        Section::Trigger => return super::gameplay_popup(app, vertices, hits, offset),
        Section::State => states(app, vertices, hits, offset),
        Section::Events | Section::Conditions | Section::Actions | Section::ChooseCondition => {
            events::draw(app, vertices, hits, section, offset);
        }
        Section::Source => source(app, vertices, hits, offset),
        Section::Modes | Section::Presets => {
            super::super::tools::game_modes::draw(app, vertices, hits, page);
        }
        Section::Horde => horde(app, doc, vertices, hits),
        Section::Windows => horde_windows::draw(app.selected, doc, vertices, hits, offset),
        Section::Spawns => horde_spawns::draw(doc, vertices, hits, offset),
        Section::Economy | Section::Switches => {
            horde_economy_pages(app, doc, vertices, hits, section, offset);
        }
        Section::Light
        | Section::Physics
        | Section::Ai
        | Section::Identity
        | Section::Audio
        | Section::Map
        | Section::Finishes
        | Section::Player
        | Section::Carry
        | Section::Health
        | Section::EntityHealth
        | Section::Tools
        | Section::Movement
        | Section::Pistol => draw_fields(app, doc, vertices, hits, page),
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

fn draw_fields(
    app: &App,
    doc: &Document,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    page: Page,
) {
    let id = app.selected;
    let Page { section, offset } = page;
    let object = id.and_then(|selected| doc.capability_object(selected));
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
            | Target::Variant(_)
            | Target::Light(_)
            | Target::Binding(_)
            | Target::Condition(_, _) => true,
        })
        .collect();
    form(app, vertices, hits, &visible_fields, section, offset);
    if section == Section::Ai {
        button(
            vertices,
            hits,
            [198.0, 83.0, 62.0, 10.0],
            if matches!(id, Some(ObjectId::SpawnPoint(_))) {
                "Template AI >"
            } else {
                "Behaviors >"
            },
            Action::Behavior(crate::editor::tools::behavior::Command::Open),
            id.is_some_and(|owner| app.editable(owner)),
        );
    }
    if section == Section::Pistol {
        manage::toggle(
            app,
            vertices,
            hits,
            Capability::NpcPistol,
            [263.0, 83.0, 117.0, 10.0],
        );
    }
    if matches!(
        section,
        Section::Carry | Section::Ai | Section::Audio | Section::Identity
    ) && Section::Manage.supports(id)
    {
        button(
            vertices,
            hits,
            [263.0, 83.0, 117.0, 10.0],
            "Manage components >",
            Action::Components(Section::Manage.first()),
            true,
        );
    }
    if visible_fields.is_empty() {
        text(
            vertices,
            "Add this component to start editing its settings.",
            140.0,
            110.0,
            MUTED,
            60,
        );
    }
    health_navigation(app, vertices, hits, section);
    if section == Section::Physics && matches!(id, Some(ObjectId::Prop(_))) {
        button(
            vertices,
            hits,
            [200.0, 83.0, 180.0, 10.0],
            "Use fitted catalog fixed shape",
            Action::CatalogFixedShape,
            true,
        );
    }
    if section == Section::Light && matches!(id, Some(ObjectId::Prop(_))) {
        button(
            vertices,
            hits,
            [263.0, 83.0, 117.0, 10.0],
            "Attached sources >",
            Action::Components(Section::Source.first()),
            true,
        );
    }
}

fn component_fields(doc: &Document, id: Option<ObjectId>, section: Section) -> Vec<Field> {
    match section {
        Section::Light => fields::lighting(if let Some(ObjectId::Light(index)) = id {
            doc.level().ceiling_lights.get(index)
        } else {
            None
        }),
        Section::Physics => fields::physics(),
        Section::Ai => fields::ai(),
        Section::Identity => id.map_or_else(Vec::new, |selected| identity_fields(doc, selected)),
        Section::Audio => fields::audio(),
        Section::Map => fields::map(),
        Section::Finishes => fields::finishes(),
        Section::Player => fields::player(),
        Section::Carry => fields::carry(),
        Section::Health => fields::health(),
        Section::EntityHealth => fields::entity_health(),
        Section::Tools => fields::tools(),
        Section::Movement => fields::mode(),
        Section::Pistol => fields::npc_pistol(),
        Section::Hub
        | Section::Manage
        | Section::Trigger
        | Section::Component(_)
        | Section::State
        | Section::Events
        | Section::Conditions
        | Section::Actions
        | Section::ChooseCondition
        | Section::Source
        | Section::Modes
        | Section::Presets
        | Section::Horde
        | Section::Windows
        | Section::Spawns
        | Section::Economy
        | Section::Switches => Vec::new(),
    }
}

fn section_back(vertices: &mut Paint<'_>, hits: &mut Vec<Hit>, section: Section) {
    if section != Section::Hub {
        let (label, parent) = match section {
            Section::Health
            | Section::Tools
            | Section::Presets
            | Section::Movement
            | Section::Horde => ("< Modes", Section::Modes),
            Section::Windows | Section::Spawns | Section::Economy => ("< Horde", Section::Horde),
            Section::Switches => ("< Economy", Section::Economy),
            Section::ChooseCondition => ("< Conditions", Section::Conditions),
            Section::Actions | Section::Conditions => ("< Events", Section::Events),
            Section::Source => ("< Lighting", Section::Light),
            Section::Player | Section::Finishes => ("< Map", Section::Map),
            Section::Component(_) => ("< List", Section::Manage),
            Section::Hub
            | Section::Manage
            | Section::Trigger
            | Section::State
            | Section::Events
            | Section::Light
            | Section::Physics
            | Section::Ai
            | Section::Identity
            | Section::Audio
            | Section::Map
            | Section::Carry
            | Section::EntityHealth
            | Section::Modes
            | Section::Pistol => ("< Sections", Section::Hub),
        };
        button(
            vertices,
            hits,
            [140.0, 83.0, 55.0, 10.0],
            label,
            Action::Components(if let Section::Component(kind) = section {
                parent.at(manage::index(kind))
            } else {
                parent.first()
            }),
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

fn wave_fields(app: &App, doc: &Document, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let rules = doc
        .level()
        .game_mode
        .as_ref()
        .and_then(|mode| mode.zombie_horde);
    let alternating = rules.is_some_and(|mode| mode.alternating_waves);
    let delay_field = Field::new(
        Target::ZombieHorde,
        "round_delay_seconds",
        "Round delay (s)",
        Kind::Number,
        "null",
    );
    field_button(app, vertices, hits, delay_field, [252.0, 97.0, 128.0, 11.0]);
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

fn horde(app: &App, doc: &Document, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let enabled = crate::engine::level::zombie_horde::enabled(doc.level());
    button(
        vertices,
        hits,
        [199.0, 83.0, 61.0, 10.0],
        "Windows >",
        Action::Components(Section::Windows.first()),
        true,
    );
    button(
        vertices,
        hits,
        [313.0, 187.0, 67.0, 8.0],
        "Spawns >",
        Action::Components(Section::Spawns.first()),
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
            Action::Components(Section::Economy.first()),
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
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    section: Section,
    offset: usize,
) {
    if crate::engine::level::zombie_horde::enabled(doc.level()) {
        if section == Section::Economy {
            horde_economy(app, doc, v, hits);
        } else {
            horde_switches(app, doc, v, hits, offset);
        }
    }
}

fn horde_economy(app: &App, doc: &Document, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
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
        Action::Components(Section::Switches.first()),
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
    v: &mut Paint<'_>,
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
    pagination(v, hits, Section::Switches, page, pages);
}

fn player_navigation(vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    button(
        vertices,
        hits,
        [140.0, 147.0, 117.0, 13.0],
        "Pick floor in scene >",
        Action::PlayerPick,
        true,
    );
    button(
        vertices,
        hits,
        [263.0, 147.0, 117.0, 13.0],
        "Face camera direction",
        Action::PlayerFace,
        true,
    );
    text(
        vertices,
        "Player Start is saved with the level.",
        140.0,
        168.0,
        MUTED,
        59,
    );
    text(
        vertices,
        "Play Here only changes the next test.",
        140.0,
        179.0,
        MUTED,
        59,
    );
}

fn health_navigation(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>, section: Section) {
    if section == Section::Player {
        player_navigation(vertices, hits);
    }
    if section == Section::Finishes {
        text(
            vertices,
            "Only surfaces using defaults will change.",
            140.0,
            177.0,
            MUTED,
            59,
        );
    }
    if section == Section::EntityHealth {
        manage::toggle(
            app,
            vertices,
            hits,
            Capability::Health,
            [263.0, 83.0, 117.0, 10.0],
        );
    }
    if section == Section::Movement {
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
    if section == Section::Health {
        text(
            vertices,
            "1 HP = half a heart. Recovery options can be combined.",
            140.0,
            174.0,
            MUTED,
            68,
        );
    }
    if section == Section::Map {
        map_settings_help(vertices, hits);
    }
}

fn map_settings_help(vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    for (x, width, label, destination) in [
        (198.0, 35.0, "Tools >", Section::Tools),
        (236.0, 45.0, "Finishes >", Section::Finishes),
        (284.0, 55.0, "Start pose >", Section::Player),
        (342.0, 38.0, "Health >", Section::Health),
    ] {
        button(
            vertices,
            hits,
            [x, 83.0, width, 10.0],
            label,
            Action::Components(destination.first()),
            true,
        );
    }
    text(
        vertices,
        "An unlocked setting follows the player's preferences.",
        140.0,
        174.0,
        MUTED,
        68,
    );
}

const fn section_title(section: Section) -> &'static str {
    match section {
        Section::State => "TYPED STATE",
        Section::Events => "EVENTS",
        Section::Conditions => "EVENT CONDITIONS",
        Section::Actions => "EVENT ACTIONS",
        Section::Light => "LIGHT CONTROLLER",
        Section::Physics => "PHYSICS DETAILS",
        Section::Ai => "AI AND BEAM RESPONSE",
        Section::Identity => "IDENTITY / INTERACTION",
        Section::Audio => "ATTACHED AUDIO",
        Section::Map => "MAP SETTINGS",
        Section::Finishes => "DEFAULT FINISHES",
        Section::Player => "PLAYER START",
        Section::Modes => "GAME MODES",
        Section::Presets => "SAVED GAME MODES",
        Section::Movement => "MODE NAME AND MOVEMENT",
        Section::Pistol => "NPC PISTOL",
        Section::Horde => "ZOMBIE HORDE",
        Section::Windows => "HORDE WINDOW ENTRIES",
        Section::Spawns => "HORDE SPAWNS",
        Section::Economy => "HORDE ECONOMY",
        Section::Switches => "HORDE WALL SWITCHES",
        Section::ChooseCondition => "CHOOSE STATE CONDITION",
        Section::Source => "ATTACHED SOURCE",
        Section::Carry => "NPC ITEM HANDOFF",
        Section::Health => "PLAYER HEALTH / MAP RULES",
        Section::EntityHealth => "ENTITY HEALTH",
        Section::Tools => "MAP TOOL INVENTORY",
        Section::Hub => "CAPABILITIES",
        Section::Manage => "MANAGE COMPONENTS",
        Section::Trigger => "TRIGGER VOLUME",
        Section::Component(kind) => manage::title(kind),
    }
}
fn hub(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    for (index, (label, page)) in [
        ("Identity / interaction", Section::Identity),
        ("Typed state", Section::State),
        ("Events / scripts", Section::Events),
        ("Light controller", Section::Light),
        ("Physics details", Section::Physics),
        ("AI / beam response", Section::Ai),
        ("Attached audio", Section::Audio),
        ("Map settings", Section::Map),
        ("Game Modes", Section::Modes),
        ("NPC item handoff", Section::Carry),
        ("Entity health", Section::EntityHealth),
        ("NPC pistol", Section::Pistol),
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
            Action::Components(page.first()),
            page.supports(app.selected)
                && (page != Section::State || choices::state_blocked(app).is_none())
                && (!page.requires_selection() || app.selected.is_some_and(|id| app.editable(id))),
        );
    }
    native_creature_button(app, vertices, hits);
    button(
        vertices,
        hits,
        [140.0, 174.0, 117.0, 12.0],
        "Manage components >",
        Action::Components(Section::Manage.first()),
        Section::Manage.supports(app.selected) && app.selected.is_some_and(|id| app.editable(id)),
    );
    text(
        vertices,
        "Manage components to add, edit or remove.",
        140.0,
        191.0,
        MUTED,
        48,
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
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    fields: &[Field],
    section: Section,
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
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    field: Field,
    row: usize,
    start: f32,
    width: f32,
) {
    let y = f32::from(u16::try_from(row).unwrap_or(0)).mul_add(13.0, start);
    field_button(app, v, hits, field, [140.0, y, width, 11.0]);
}

fn field_button(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>, field: Field, bounds: [f32; 4]) {
    let Some(doc) = app.document.as_ref() else {
        return;
    };
    let value = app.component_field_value(doc, field);
    let display = match &value {
        Ok(current) if current.is_null() && field.target == Target::Defaults => "Inherit".into(),
        Ok(current) if current.is_null() && field.target == Target::Component("material") => {
            "Auto (first variant)".into()
        }
        Ok(current) if current.is_null() && field.target == Target::Component("nav_obstacle") => {
            "Model size".into()
        }
        Ok(current) if current.is_null() && field.target == Target::ZombieHorde => {
            "Normal spacing".into()
        }
        Ok(current) if current.is_null() => "Default".into(),
        Ok(current) => crate::editor::actions::components::plain_value(current),
        Err(message) => message.clone(),
    };
    button(
        v,
        hits,
        bounds,
        &format!("{}: {display}", field.label),
        Action::ComponentField(field),
        value.is_ok(),
    );
}

fn states(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>, offset: usize) {
    let Some((doc, id)) = app.document.as_ref().zip(app.selected) else {
        return;
    };
    let entries: Vec<_> = doc
        .capability_object(id)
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
        choices::state_blocked(app).is_none(),
    );
    pagination(v, hits, Section::State, offset, entries.len().div_ceil(3));
}

fn source(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>, index: usize) {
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
    pagination(v, hits, Section::Source, index, count);
}

pub(in crate::editor) fn pagination(
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    section: Section,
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
            Action::Components(section.at(next)),
            enabled,
        );
    }
}

pub(in crate::editor) fn draw_text(
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    field: Field,
    value: &str,
    error: Option<&str>,
    page: Page,
) {
    text(v, field.label, 140.0, 75.0, ACCENT, 65);
    text(v, value, 140.0, 98.0, INK, 68);
    if let Some(message) = error {
        crate::editor::build::feedback::draw_field_error(v, message, [140.0, 115.0], 57, 4);
    } else {
        text(
            v,
            match field.kind {
                Kind::Vector if field.optional() => {
                    "Three lengths, e.g. 1, 2, 1. Blank uses model size."
                }
                Kind::Vector => "Three values separated by commas, e.g. 0, 1, 0",
                Kind::InstanceIds => "Select the NPC instances to target.",
                Kind::State => "Type the value directly. Cmd/Ctrl A clears.",
                Kind::Number if field.target == Target::Defaults => {
                    "Leave blank to inherit the material's own shine."
                }
                Kind::WholeNumber | Kind::Number if field.target == Target::ZombieHorde => {
                    fields::horde_hint(field.key)
                }
                Kind::Number if field.optional() => "Leave blank to restore the default.",
                Kind::Text if field.target == Target::Map && field.key == "name" => {
                    "Shown in Pause. Set the Explore title in Project."
                }
                Kind::Text => "Empty clears an optional value. Cmd/Ctrl A clears.",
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
    button(
        v,
        hits,
        [230.0, 169.0, 80.0, 12.0],
        "Cancel",
        Action::Components(page),
        true,
    );
}

fn native_creature_button(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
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
