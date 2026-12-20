//! Selection-specific capability layouts.

use super::{Action, App, C, Hit, MUTED, ObjectId, S, Vertex, button, property, text};
use crate::editor::gameplay_actions::number_label;

pub(super) fn light_sheet(
    app: &App,
    vertices: &mut Vec<Vertex>,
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
            "Mount: Wall >"
        } else {
            "Mount: Ceiling >"
        },
        Action::ToggleLightMount,
        true,
    );
    button(
        vertices,
        hits,
        [140.0, 181.0, 240.0, 11.0],
        "Light flicker / glow >",
        Action::Flicker(crate::editor::flicker::Command::Open),
        true,
    );
}

pub(super) fn audio_sheet(
    app: &App,
    vertices: &mut Vec<Vertex>,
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
}

pub(super) fn spawn_sheet(
    app: &App,
    vertices: &mut Vec<Vertex>,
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
    property(app, vertices, hits, 2, false, "Spawn zone", S::SpawnZone);
    if point.is_some_and(|p| p.zone.is_some()) {
        for (row, right, label, setting) in [
            (2, true, number_label(S::ZoneCount), S::ZoneCount),
            (3, false, number_label(S::ZoneCooldown), S::ZoneCooldown),
            (4, false, number_label(S::ZoneWidth), S::ZoneWidth),
            (4, true, number_label(S::ZoneDepth), S::ZoneDepth),
        ] {
            property(app, vertices, hits, row, right, label, setting);
        }
    }
    if template.is_some_and(|definition| {
        matches!(
            definition.model.as_str(),
            "mannequin" | "core:mannequin_black"
        )
    }) {
        button(
            vertices,
            hits,
            [140.0, 190.0, 117.0, 11.0],
            "Template NPC pistol >",
            Action::Components(20),
            true,
        );
    }
}

pub(super) fn door_sheet(
    app: &App,
    vertices: &mut Vec<Vertex>,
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

fn checkpoint_field(app: &App, vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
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
    vertices: &mut Vec<Vertex>,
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
    let instance = filter
        .and_then(|record| record.get("instance"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    button(
        vertices,
        hits,
        [140.0, 83.0, 240.0, 11.0],
        &format!("Occupants: {kind} {instance}"),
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
            97.0,
            240.0,
        );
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
            1,
            97.0,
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
        121.0,
        240.0,
    );
    property(app, vertices, hits, 3, false, "Occupancy", S::Aggregate);
    button(
        vertices,
        hits,
        [263.0, 134.0, 117.0, 11.0],
        "Events / actions >",
        Action::Components(2),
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

pub(super) fn prop_sheet(
    app: &App,
    vertices: &mut Vec<Vertex>,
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

pub(super) fn fog_sheet(
    app: &App,
    vertices: &mut Vec<Vertex>,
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
