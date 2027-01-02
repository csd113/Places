//! Selection-specific capability layouts.

use super::{Action, App, C, Hit, MUTED, ObjectId, Paint, S, button, property, text};
use crate::editor::actions::gameplay::number_label;

pub(super) fn light_sheet(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    object: Option<&serde_json::Value>,
) {
    button(
        vertices,
        hits,
        [140.0, 83.0, 240.0, 10.0],
        object
            .and_then(|record| record.get("fixture"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Fixture >"),
        Action::GamePick(C::Fixture),
        true,
    );
    for (row, right, label, setting) in [
        (0, false, number_label(S::Brightness), S::Brightness),
        (0, true, number_label(S::Range), S::Range),
        (1, false, number_label(S::Red), S::Red),
        (1, true, number_label(S::Green), S::Green),
        (2, false, number_label(S::Blue), S::Blue),
        (2, true, number_label(S::Emission), S::Emission),
        (3, false, "Casts light", S::Enabled),
        (3, true, "Switchable", S::Switchable),
    ] {
        property(app, vertices, hits, row, right, label, setting);
    }
    text(
        vertices,
        "Mount surface aligns the fixture back to a wall/ceiling.",
        140.0,
        153.0,
        MUTED,
        68,
    );
    button(
        vertices,
        hits,
        [140.0, 165.0, 117.0, 11.0],
        "Mount surface",
        Action::MountSurface,
        true,
    );
    button(
        vertices,
        hits,
        [263.0, 165.0, 117.0, 11.0],
        if object
            .and_then(|record| record.get("mount"))
            .and_then(serde_json::Value::as_str)
            == Some("wall")
        {
            "Wall > ceiling..."
        } else {
            "Ceiling > wall..."
        },
        Action::ToggleLightMount,
        true,
    );
    button(
        vertices,
        hits,
        [140.0, 181.0, 117.0, 11.0],
        "Flicker / glow >",
        Action::Flicker(crate::editor::tools::flicker::Command::Open),
        true,
    );
    button(
        vertices,
        hits,
        [263.0, 181.0, 117.0, 11.0],
        "Fixture details >",
        Action::Author(crate::editor::authoring::Command::Open(
            crate::editor::authoring::Tool::Light,
        )),
        true,
    );
}

pub(super) fn audio_sheet(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    object: Option<&serde_json::Value>,
) {
    button(
        vertices,
        hits,
        [140.0, 83.0, 240.0, 10.0],
        object
            .and_then(|record| record.get("sound"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Sound >"),
        Action::GamePick(C::Sound),
        true,
    );
    for (row, right, label, setting) in [
        (0, false, number_label(S::Gain), S::Gain),
        (0, true, "Positional", S::Spatial),
        (1, false, "Loop", S::Loop),
        (1, true, "Play on load", S::Playing),
        (2, false, "Enabled", S::Enabled),
        (2, true, number_label(S::AudioNear), S::AudioNear),
        (3, false, number_label(S::AudioFar), S::AudioFar),
    ] {
        property(app, vertices, hits, row, right, label, setting);
    }
    let custom = object
        .and_then(|record| record.get("attenuation"))
        .is_some_and(serde_json::Value::is_array);
    let installed = object
        .and_then(|record| record.get("sound")?.as_str())
        .is_some_and(|cue| app.sound_catalog.hearing_profile(cue).is_some());
    let real = object.and_then(|record| record.get("time_domain")?.as_str()) == Some("real");
    button(
        vertices,
        hits,
        [263.0, 134.0, 117.0, 11.0],
        if real { "Clock: Real" } else { "Clock: World" },
        Action::EmitterClock,
        true,
    );
    button(
        vertices,
        hits,
        [140.0, 147.0, 117.0, 11.0],
        "Use cue range",
        Action::EmitterReset,
        custom && installed,
    );
    text(
        vertices,
        if custom { "Custom range" } else { "Cue range" },
        263.0,
        149.0,
        MUTED,
        28,
    );
    text(
        vertices,
        "Positional off = ambient throughout the level.",
        140.0,
        164.0,
        MUTED,
        68,
    );
    text(
        vertices,
        "Play on load off lets triggers start the cue.",
        140.0,
        174.0,
        MUTED,
        68,
    );
    text(
        vertices,
        if real {
            "Real keeps pitch when the world slows."
        } else {
            "World follows simulation speed and pauses."
        },
        140.0,
        184.0,
        MUTED,
        58,
    );
}

pub(super) fn spawn_sheet(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    _object: Option<&serde_json::Value>,
    i: usize,
) {
    let Some(doc) = app.document.as_ref() else {
        return;
    };

    let point = doc.level().spawn_points.get(i);
    let template = point.and_then(|p| {
        doc.level()
            .spawn_templates
            .iter()
            .find(|record| record.id == p.template)
    });
    button(
        vertices,
        hits,
        [140.0, 83.0, 240.0, 10.0],
        template.map_or("Choose model >", |record| record.model.as_str()),
        Action::GamePick(C::EntityModel),
        true,
    );
    property(
        app,
        vertices,
        hits,
        0,
        false,
        number_label(S::Lifetime),
        S::Lifetime,
    );
    property(app, vertices, hits, 6, false, "Shadow only", S::ShadowOnly);
    property(
        app,
        vertices,
        hits,
        5,
        false,
        number_label(S::SpawnScale),
        S::SpawnScale,
    );
    button(
        vertices,
        hits,
        [263.0, 173.0, 117.0, 11.0],
        "Appearance >",
        Action::GamePick(C::CharacterAppearance),
        true,
    );
    button(
        vertices,
        hits,
        [263.0, 95.0, 117.0, 11.0],
        &format!(
            "Behavior: {} >",
            behavior_name(template.map(|definition| definition.components.as_slice()))
        ),
        Action::GamePick(C::EntityBehavior),
        true,
    );
    button(
        vertices,
        hits,
        [140.0, 109.0, 240.0, 11.0],
        &format!(
            "Template: {} >",
            point.map_or("?", |definition| definition.template.as_str())
        ),
        Action::GamePick(C::SpawnTemplate),
        true,
    );
    spawn_zone_controls(app, vertices, hits, point.is_some_and(|p| p.zone.is_some()));
    template_controls(
        vertices,
        hits,
        template.map(|definition| definition.model.as_str()),
    );
}

fn spawn_zone_controls(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>, active: bool) {
    property(app, vertices, hits, 2, false, "Spawn zone", S::SpawnZone);
    if active {
        for (row, right, label, setting) in [
            (2, true, number_label(S::ZoneCount), S::ZoneCount),
            (3, false, number_label(S::ZoneCooldown), S::ZoneCooldown),
            (4, false, number_label(S::ZoneWidth), S::ZoneWidth),
            (4, true, number_label(S::ZoneDepth), S::ZoneDepth),
        ] {
            property(app, vertices, hits, row, right, label, setting);
        }
    }
}

fn template_controls(vertices: &mut Paint<'_>, hits: &mut Vec<Hit>, model: Option<&str>) {
    button(
        vertices,
        hits,
        [263.0, 134.0, 117.0, 11.0],
        "Template components >",
        Action::Components(crate::editor::ui::components::Section::Manage.first()),
        model.is_some(),
    );
    if matches!(model, Some("mannequin" | "core:mannequin_black")) {
        button(
            vertices,
            hits,
            [263.0, 160.0, 117.0, 11.0],
            "Template NPC pistol >",
            Action::Components(crate::editor::ui::components::Section::Pistol.first()),
            true,
        );
    }
}

pub(super) fn door_sheet(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    _object: Option<&serde_json::Value>,
) {
    text(
        vertices,
        "Closed on load / E interacts / hinge coordinates",
        140.0,
        84.0,
        MUTED,
        68,
    );
    for (row, right, label, setting) in [
        (0, false, "Two-way", S::Bidirectional),
        (0, true, "Locked", S::Locked),
        (1, false, number_label(S::Swing), S::Swing),
        (1, true, number_label(S::Speed), S::Speed),
    ] {
        property(app, vertices, hits, row, right, label, setting);
    }
    text(
        vertices,
        "Leaf width/height/thickness are in Transform.",
        140.0,
        132.0,
        MUTED,
        68,
    );
    text(
        vertices,
        "Place its hinge in an existing wall opening.",
        140.0,
        144.0,
        MUTED,
        68,
    );
    super::super::popup_button(
        vertices,
        hits,
        [140.0, 160.0, 240.0, 12.0],
        "Door styles >",
        Action::DoorAssets,
    );
}

fn checkpoint_field(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    use crate::editor::document::components::{Field, Kind, Target};
    let checkpoint = app
        .document
        .as_ref()
        .zip(app.selected)
        .and_then(|(doc, id)| doc.checkpoint_name(id));
    if checkpoint.is_some() {
        super::super::components::field_row(
            app,
            vertices,
            hits,
            Field::new(
                Target::Object,
                "checkpoint_name",
                "Checkpoint name",
                Kind::Text,
                "\"Checkpoint\"",
            ),
            0,
            145.0,
            240.0,
        );
    } else {
        button(
            vertices,
            hits,
            [140.0, 145.0, 240.0, 11.0],
            "Use as checkpoint",
            Action::TriggerCheckpoint,
            true,
        );
    }
}

pub(super) fn trigger_sheet(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    object: Option<&serde_json::Value>,
    _page: usize,
) {
    use crate::editor::document::components::{Field, Kind, Target};
    checkpoint_field(app, vertices, hits);
    let filter = object.and_then(|record| record.get("filter"));
    let kind = filter
        .and_then(|record| record.get("kind"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("player");
    let occupants = trigger_occupants(kind, filter);
    button(
        vertices,
        hits,
        [140.0, 83.0, 240.0, 11.0],
        &format!("Occupants: {occupants}"),
        Action::GamePick(C::Filter),
        true,
    );
    if kind == "item" {
        super::super::components::field_row(
            app,
            vertices,
            hits,
            Field::new(
                Target::Filter,
                "held",
                "Held policy",
                Kind::Choice(&["any", "unheld", "held"]),
                "\"any\"",
            ),
            0,
            96.0,
            240.0,
        );
    }
    if matches!(kind, "item" | "any" | "carryable") {
        super::super::components::field_row(
            app,
            vertices,
            hits,
            Field::new(
                Target::Object,
                "item_receipt",
                "Item receipt",
                Kind::Choice(&["overlap", "centre", "settled_centre"]),
                "\"overlap\"",
            ),
            usize::from(kind == "item"),
            96.0,
            240.0,
        );
    }
    super::super::components::field_row(
        app,
        vertices,
        hits,
        Field::new(
            Target::Object,
            "dwell_seconds",
            "Dwell seconds",
            Kind::Number,
            "1.0",
        ),
        0,
        122.0,
        240.0,
    );
    property(app, vertices, hits, 3, false, "Occupancy", S::Aggregate);
    button(
        vertices,
        hits,
        [263.0, 134.0, 117.0, 11.0],
        "Events / actions >",
        Action::Components(crate::editor::ui::components::Section::Events.first()),
        true,
    );
    text(
        vertices,
        "Checkpoints save once on each eligible entry.",
        140.0,
        164.0,
        MUTED,
        68,
    );
    text(
        vertices,
        "Level setting: Project > Gameplay saves.",
        140.0,
        176.0,
        MUTED,
        68,
    );
}

fn trigger_occupants(kind: &str, filter: Option<&serde_json::Value>) -> String {
    let read = |key: &str| filter?.get(key)?.as_str();
    match (read("asset"), read("instance")) {
        (Some(model), Some(id)) => format!("{kind} / {model} / {id}"),
        (Some(model), None) => format!("{kind} model / {model}"),
        (None, Some(id)) => format!("{kind} / {id}"),
        (None, None) => kind.into(),
    }
}

pub(super) fn prop_sheet(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    _object: Option<&serde_json::Value>,
    index: usize,
) {
    let Some(doc) = app.document.as_ref() else {
        return;
    };

    let prop = doc.level().props.get(index);
    button(
        vertices,
        hits,
        [263.0, 158.0, 117.0, 11.0],
        &format!(
            "Behavior: {} >",
            behavior_name(prop.map(|definition| definition.components.as_slice()))
        ),
        Action::GamePick(C::EntityBehavior),
        true,
    );
    button(
        vertices,
        hits,
        [140.0, 83.0, 240.0, 10.0],
        prop.map_or("Entity model >", |record| record.model.as_str()),
        Action::Assets,
        true,
    );
    button(
        vertices,
        hits,
        [263.0, 119.0, 117.0, 11.0],
        "Appearance >",
        Action::GamePick(C::CharacterAppearance),
        true,
    );
    for (row, right, label, setting) in [
        (0, false, "Physics", S::Physics),
        (0, true, "Solid", S::Solid),
        (1, false, "Pickup", S::Pickup),
        (1, true, number_label(S::Mass), S::Mass),
        (2, false, "Shadow only", S::ShadowOnly),
    ] {
        property(app, vertices, hits, row, right, label, setting);
    }
    text(
        vertices,
        "Shadow only: real flashlight shadow; mesh hidden.",
        140.0,
        133.0,
        MUTED,
        68,
    );
    prop_lifecycle(vertices, hits, prop);
    button(
        vertices,
        hits,
        [140.0, 158.0, 117.0, 11.0],
        "Mount surface",
        Action::MountSurface,
        true,
    );
    if let Some(feltling) =
        prop.filter(|record| record.model == crate::engine::props::feltling_costume::FELTLING_ID)
    {
        button(
            vertices,
            hits,
            [140.0, 172.0, 240.0, 11.0],
            if feltling.feltling_costume.is_some() {
                "Elf outfit: On"
            } else {
                "Elf outfit: Off"
            },
            Action::ToggleFeltlingElf,
            true,
        );
    }
}

fn prop_lifecycle(
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    prop: Option<&crate::engine::level::PropDef>,
) {
    if let Some(profile) = prop
        .and_then(|record| record.physics.as_ref())
        .filter(|profile| profile.motion == crate::engine::physics::BodyMotion::Dynamic)
    {
        let checked = if profile.npc_only_movement {
            "[x]"
        } else {
            "[ ]"
        };
        button(
            vertices,
            hits,
            [140.0, 140.0, 240.0, 13.0],
            &format!("{checked} Only NPCs can move this prop"),
            Action::GameSetting(S::NpcOnlyMovement),
            true,
        );
    } else if let Some(actor) = prop.filter(|record| record.supports_lifecycle()) {
        button(
            vertices,
            hits,
            [140.0, 141.0, 240.0, 12.0],
            if actor.starts_active() {
                "[x] Start active   /   in play at load"
            } else {
                "[ ] Start active   /   absent until activated"
            },
            Action::GameSetting(S::StartActive),
            true,
        );
    } else {
        text(
            vertices,
            "Yaw, pitch and roll allow intentional intersections.",
            140.0,
            140.0,
            MUTED,
            68,
        );
    }
}

pub(super) fn fog_sheet(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    _object: Option<&serde_json::Value>,
    id: ObjectId,
) {
    for (row, right, label, setting) in [
        (0, false, number_label(S::FogDensity), S::FogDensity),
        (0, true, number_label(S::FogFalloff), S::FogFalloff),
        (1, false, number_label(S::Red), S::Red),
        (1, true, number_label(S::Green), S::Green),
        (2, false, number_label(S::Blue), S::Blue),
    ] {
        property(app, vertices, hits, row, right, label, setting);
    }
    text(
        vertices,
        if matches!(id, ObjectId::GroundFog(_)) {
            "Ground layer fades upward from its base."
        } else {
            "Regional fog fills the authored bounding box."
        },
        140.0,
        144.0,
        MUTED,
        68,
    );
    text(
        vertices,
        "Use Lighting preview to inspect the atmosphere.",
        140.0,
        157.0,
        MUTED,
        68,
    );
}

fn behavior_name(components: Option<&[crate::engine::level::ComponentDef]>) -> &str {
    components
        .and_then(|entries| {
            entries.iter().find_map(|component| {
                if let crate::engine::level::ComponentDef::Ai(ai) = component {
                    Some(ai.behavior.name())
                } else {
                    None
                }
            })
        })
        .unwrap_or("decorative")
}
