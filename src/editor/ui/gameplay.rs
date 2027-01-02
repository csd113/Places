//! Compact creation and contextual capability sheets keep the viewport central.

mod sheets;
use sheets::{
    audio_sheet, door_sheet, fog_sheet, light_sheet, prop_sheet, spawn_sheet, trigger_sheet,
};

use super::{ACCENT, Action, Hit, INK, MUTED, Paint, button, text};
use crate::editor::App;
use crate::editor::actions::gameplay::GameplayChoice as C;
use crate::editor::document::{GameplaySetting as S, ObjectId, ObjectKind};

pub(in crate::editor) fn create_popup(vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    text(vertices, "ADD TO SCENE", 140.0, 73.0, ACCENT, 60);
    text(
        vertices,
        "Built-ins / edit properties after placement",
        140.0,
        83.0,
        MUTED,
        65,
    );
    for (index, (label, kind)) in [
        ("Static prop (catalog)", ObjectKind::Prop),
        ("Light fixture", ObjectKind::Light),
        ("Ambient / positional sound", ObjectKind::Audio),
        ("Entity", ObjectKind::Entity),
        ("Door (closed)", ObjectKind::Door),
        ("Trigger volume", ObjectKind::Trigger),
        ("Regional box fog", ObjectKind::FogRegion),
        ("Ground fog", ObjectKind::GroundFog),
        ("Entity spawn point", ObjectKind::SpawnPoint),
    ]
    .into_iter()
    .enumerate()
    {
        let y = f32::from(u16::try_from(index).unwrap_or(0)).mul_add(11.0, 90.0);
        button(
            vertices,
            hits,
            [140.0, y, 240.0, 10.0],
            label,
            Action::Add(kind),
            true,
        );
    }
    button(
        vertices,
        hits,
        [140.0, 218.0, 240.0, 12.0],
        "Light: enter coordinates >",
        Action::Author(crate::editor::authoring::Command::Create(
            crate::editor::authoring::Tool::Light,
        )),
        true,
    );
    button(
        vertices,
        hits,
        [263.0, 204.0, 117.0, 12.0],
        "Sign artwork >",
        Action::Sign(crate::editor::tools::signs::Command::Pick),
        true,
    );
    button(
        vertices,
        hits,
        [140.0, 204.0, 117.0, 12.0],
        "Add Wall Sign",
        Action::Sign(crate::editor::tools::signs::Command::Add),
        true,
    );
    button(
        vertices,
        hits,
        [140.0, 190.0, 180.0, 12.0],
        "Checkpoint volume",
        Action::AddCheckpoint,
        true,
    );
    button(
        vertices,
        hits,
        [330.0, 190.0, 50.0, 12.0],
        "Close",
        Action::ClosePopup,
        true,
    );
    button(
        vertices,
        hits,
        [140.0, 233.0, 240.0, 12.0],
        "Physics Prop >",
        Action::OpenPhysicsProp,
        true,
    );
}

pub(in crate::editor) fn physics_prop_popup(
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    model: &str,
    options: crate::editor::document::physics_placement::Options,
    pickup_available: bool,
) {
    text(vertices, "PLACE PHYSICS PROP", 140.0, 75.0, ACCENT, 56);
    text(vertices, model, 140.0, 90.0, INK, 58);
    for (y, checked, label, action, enabled) in [
        (
            107.0,
            options.locked,
            "Lock Object Physics",
            Action::TogglePhysicsPropLock,
            !options.npc_only_movement,
        ),
        (
            124.0,
            options.allow_pickup,
            "Allow Physics Block Pickup",
            Action::TogglePhysicsPropPickup,
            pickup_available,
        ),
        (
            141.0,
            options.npc_only_movement,
            "Only NPCs can move this prop",
            Action::TogglePhysicsPropNpcOnly,
            !options.locked,
        ),
    ] {
        let check = if checked { "[x]" } else { "[ ]" };
        button(
            vertices,
            hits,
            [140.0, y, 240.0, 14.0],
            &format!("{check} {label}"),
            action,
            enabled,
        );
    }
    let hint = if options.npc_only_movement {
        "Solid and fixed until an NPC carries it."
    } else if pickup_available {
        "Locked objects stay fixed and cannot be picked up."
    } else {
        "This catalog model does not allow player pickup."
    };
    text(vertices, hint, 140.0, 160.0, MUTED, 58);
    button(
        vertices,
        hits,
        [140.0, 175.0, 112.0, 14.0],
        "Place Physics Prop",
        Action::PlacePhysicsProp,
        true,
    );
    button(
        vertices,
        hits,
        [269.0, 175.0, 111.0, 14.0],
        "Cancel",
        Action::ClosePopup,
        true,
    );
}

fn property(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    row: u16,
    right: bool,
    label: &str,
    setting: S,
) {
    let Some((doc, id)) = app.document.as_ref().zip(app.selected) else {
        return;
    };
    let value = doc.gameplay_value(id, setting, &app.sound_catalog);
    let display = if setting == S::Physics {
        if matches!(id,ObjectId::Prop(i) if doc.level().props.get(i).is_some_and(|record|record.physics.is_some()))
        {
            "On".into()
        } else {
            "Off".into()
        }
    } else if let Some(flag) = value.as_bool() {
        if flag { "On".into() } else { "Off".into() }
    } else if let Some(number) = value.as_f64() {
        format!("{number:.2}")
    } else {
        value.as_str().unwrap_or("-").into()
    };
    let x = if right { 263.0 } else { 140.0 };
    let y = f32::from(row).mul_add(13.0, 95.0);
    button(
        vertices,
        hits,
        [x, y, 117.0, 11.0],
        &format!("{label}: {display}"),
        Action::GameSetting(setting),
        if matches!(setting, S::AudioNear | S::AudioFar) {
            value.is_number()
        } else {
            !matches!(setting, S::Pickup | S::Mass)
                || matches!(id,ObjectId::Prop(index) if doc.level().props.get(index).is_some_and(|prop|prop.physics.is_some()))
        },
    );
}

pub(in crate::editor) fn gameplay_popup(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    page: usize,
) {
    let Some((doc, id)) = app.document.as_ref().zip(app.selected) else {
        text(vertices, "Select an object", 140.0, 80.0, INK, 50);
        return;
    };
    let (collection, object_index) = id.collection();
    let object = doc
        .raw()
        .get(collection)
        .and_then(|record| record.get(object_index));
    let resolved = doc.reference_identity(id);
    let identity = resolved
        .as_deref()
        .or_else(|| {
            object
                .and_then(|record| record.get("id"))
                .and_then(serde_json::Value::as_str)
        })
        .unwrap_or("Placed object");
    let heading = match id {
        ObjectId::Light(_) => "LIGHT",
        ObjectId::Audio(_) => "SOUND",
        ObjectId::Door(_) => "DOOR",
        ObjectId::Trigger(_) => "TRIGGER",
        ObjectId::SpawnPoint(_) => "SPAWN POINT",
        ObjectId::FogRegion(_) => "REGIONAL FOG",
        ObjectId::GroundFog(_) => "GROUND FOG",
        ObjectId::Prop(_) => "PROP / ENTITY",
        ObjectId::Decal(_)
        | ObjectId::Column(_)
        | ObjectId::Pillar(_)
        | ObjectId::ArcWall(_)
        | ObjectId::Room(_)
        | ObjectId::Wall(_)
        | ObjectId::WallSegment(_)
        | ObjectId::Ramp(_)
        | ObjectId::FloorRegion(_) => "GEOMETRY",
    };
    text(
        vertices,
        &format!("{heading} / {identity}"),
        140.0,
        73.0,
        ACCENT,
        66,
    );
    match id {
        ObjectId::Light(_) => light_sheet(app, vertices, hits, object),
        ObjectId::Audio(_) => audio_sheet(app, vertices, hits, object),
        ObjectId::SpawnPoint(i) => spawn_sheet(app, vertices, hits, object, i),
        ObjectId::Door(_) => door_sheet(app, vertices, hits, object),
        ObjectId::Trigger(_) => trigger_sheet(app, vertices, hits, object, page),
        ObjectId::Prop(index) => prop_sheet(app, vertices, hits, object, index),
        ObjectId::FogRegion(_) | ObjectId::GroundFog(_) => {
            fog_sheet(app, vertices, hits, object, id);
        }
        ObjectId::Decal(_)
        | ObjectId::Column(_)
        | ObjectId::Pillar(_)
        | ObjectId::ArcWall(_)
        | ObjectId::Room(_)
        | ObjectId::Wall(_)
        | ObjectId::WallSegment(_)
        | ObjectId::Ramp(_)
        | ObjectId::FloorRegion(_) => {
            text(
                vertices,
                "Transform and Shape controls are in the inspector.",
                140.0,
                100.0,
                MUTED,
                68,
            );
        }
    }
    button(
        vertices,
        hits,
        [140.0, 196.0, 117.0, 11.0],
        "Components >",
        Action::Components(super::components::Section::Hub.first()),
        true,
    );
    button(
        vertices,
        hits,
        [330.0, 196.0, 50.0, 11.0],
        "Close",
        Action::ClosePopup,
        true,
    );
}

pub(in crate::editor) fn action_popup(vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    text(vertices, "ADD EVENT ACTION", 140.0, 73.0, ACCENT, 60);
    for (i, (label, choice)) in [
        ("Play a sound emitter", C::SoundAction),
        ("Open a door", C::DoorAction),
        ("Toggle a mechanism", C::MechanismAction),
        ("Spawn an entity at point", C::SpawnAction),
        ("Activate a physics group", C::PhysicsAction),
        ("Change project level", C::TransitionAction),
        ("Health kit / heal player", C::HealthKitAction),
    ]
    .into_iter()
    .enumerate()
    {
        let y = f32::from(u16::try_from(i).unwrap_or(0)).mul_add(15.0, 94.0);
        button(
            vertices,
            hits,
            [140.0, y, 240.0, 13.0],
            label,
            Action::GamePick(choice),
            true,
        );
    }
    button(
        vertices,
        hits,
        [330.0, 203.0, 50.0, 12.0],
        "Back",
        Action::Components(super::components::Section::Actions.first()),
        true,
    );
}

pub(in crate::editor) fn choices_popup(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    choice: C,
    page: usize,
) {
    if matches!(
        choice,
        C::NewEntity | C::NewSpawn | C::EntityModel | C::Fixture
    ) {
        super::library::draw_grid(
            app,
            vertices,
            hits,
            &app.gameplay_choices(choice),
            page,
            Some(choice),
        );
        return;
    }

    text(
        vertices,
        match choice {
            C::Filter => "TRIGGER / eligible occupants",
            C::Fixture => "BUILT-IN LIGHT FIXTURES",
            C::NewSound => "ADD SOUND / choose a cue",
            C::NewSpawn => "ADD SPAWN / choose a model",
            C::Sound => "BUILT-IN SOUND CUES",
            C::NewEntity | C::EntityModel => "BUILT-IN ENTITY MODELS",
            C::EntityBehavior => "ENTITY / shared runtime behavior",
            C::CharacterAppearance => "MANNEQUIN / shared model appearance",
            C::SpawnTemplate => "SPAWN POINT / reusable template",
            C::SoundAction => "PLAY SOUND / choose an emitter",
            C::DoorAction => "OPEN DOOR / choose a leaf",
            C::MechanismAction => "TOGGLE MECHANISM / choose a placement",
            C::SpawnAction => "SPAWN ENTITY / choose a point",
            C::PhysicsAction => "ACTIVATE PHYSICS / choose a group",
            C::TransitionAction => "TRANSITION / choose a project level",
            C::HealthKitAction => "HEALTH KIT / choose healing amount",
        },
        140.0,
        73.0,
        ACCENT,
        68,
    );
    let choices = app.gameplay_choices(choice);
    if choices.is_empty() {
        text(
            vertices,
            "Create a matching object in the scene first.",
            140.0,
            100.0,
            MUTED,
            68,
        );
    }
    for (index, label) in choices
        .iter()
        .enumerate()
        .skip(page.saturating_mul(10))
        .take(10)
    {
        let y = f32::from(u16::try_from(index % 10).unwrap_or(0)).mul_add(10.0, 85.0);
        button(
            vertices,
            hits,
            [
                140.0,
                y,
                if matches!(choice, C::Sound | C::NewSound) {
                    180.0
                } else {
                    240.0
                },
                9.0,
            ],
            label,
            Action::GameChoose(choice, index),
            true,
        );
        if matches!(choice, C::Sound | C::NewSound) {
            button(
                vertices,
                hits,
                [325.0, y, 55.0, 9.0],
                "Listen",
                Action::PreviewSound(index),
                true,
            );
        }
    }
    choice_navigation(vertices, hits, choice, page, choices.len());
}

fn choice_navigation(
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    choice: C,
    page: usize,
    count: usize,
) {
    if matches!(choice, C::Sound | C::NewSound) {
        button(
            vertices,
            hits,
            [255.0, 196.0, 65.0, 11.0],
            "Stop preview",
            Action::StopPreviewSound,
            true,
        );
    }
    for (x, label, action) in [
        (140.0, "< Prev", Action::Page(false)),
        (196.0, "Next >", Action::Page(true)),
        (
            330.0,
            "Back",
            if choice == C::NewSound {
                Action::Create
            } else {
                Action::Gameplay
            },
        ),
    ] {
        let enabled = (action != Action::Page(false) || page > 0)
            && (action != Action::Page(true) || page.saturating_add(1) < count.div_ceil(10));
        button(
            vertices,
            hits,
            [x, 196.0, 50.0, 11.0],
            label,
            action,
            enabled,
        );
    }
}
