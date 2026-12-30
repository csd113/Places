//! Component management stays scoped to the selected entity, including
//! the shared template backing a selected spawn point.
use super::{
    Action, App, Field, Hit, Kind, MUTED, ObjectId, Paint, Section, Target, Value, button, choices,
    field_button, fields, form, pagination, text,
};
use crate::editor::document::components::{Capability as C, VariantCommand as Command};

const ROWS: usize = 6;

pub(in crate::editor::ui) fn matches_row(offset: usize, word: &str) -> bool {
    C::ALL
        .into_iter()
        .skip(offset.saturating_mul(ROWS))
        .take(ROWS)
        .any(|kind| kind.key().contains(word) || title(kind).to_lowercase().contains(word))
}

pub(in crate::editor::ui) fn groups() -> impl Iterator<Item = (&'static str, super::Page)> {
    [
        ("Manage components / animation and audio", C::Animation),
        ("Components / navigation, AI and carry", C::Ai),
        ("Components / steam, water, fade and glow", C::Glow),
    ]
    .into_iter()
    .map(|(label, kind)| (label, Section::Manage.at(index(kind))))
}

pub(super) const fn title(kind: C) -> &'static str {
    match kind {
        C::Health => "Entity health",
        C::Interactable => "Interaction and prompts",
        C::Animation => "Animation",
        C::Audio => "Attached audio",
        C::Light => "Light controller",
        C::Material => "Material variants",
        C::Lifetime => "Lifetime",
        C::Steam => "Steam",
        C::Water => "Water",
        C::NavAgent => "Navigation body",
        C::NavObstacle => "Navigation obstacle",
        C::Ai => "AI behavior",
        C::LightResponse => "Light response",
        C::Fade => "Fade",
        C::Glow => "Glow",
        C::Carry => "NPC carry",
        C::NpcPistol => "NPC pistol",
        C::Balloon => "Balloon",
    }
}

pub(super) fn index(kind: C) -> usize {
    C::ALL
        .iter()
        .position(|item| *item == kind)
        .unwrap_or_default()
        / ROWS
}

pub(super) fn toggle(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>, kind: C, bounds: [f32; 4]) {
    let exists = app
        .document
        .as_ref()
        .zip(app.selected)
        .and_then(|(doc, id)| doc.capability_object(id))
        .and_then(|owner| kind.record(owner))
        .is_some();
    let (label, action) = if exists {
        ("Remove", Action::ComponentRemove(kind))
    } else {
        ("Add", Action::ComponentAdd(kind))
    };
    button(
        v,
        hits,
        bounds,
        label,
        action,
        choices::blocked(app, kind, exists).is_none(),
    );
}

fn owner_label(app: &App) -> Option<String> {
    let doc = app.document.as_ref()?;
    let id = app.selected?;
    if let ObjectId::SpawnPoint(i) = id {
        let template = &doc.level().spawn_points.get(i)?.template;
        let count = doc
            .level()
            .spawn_points
            .iter()
            .filter(|point| point.template == *template)
            .count();
        return Some(format!("{count} point(s) use template {template}"));
    }
    doc.reference_identity(id)
}

pub(super) fn list(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>, offset: usize) {
    let Some(owner) = app
        .document
        .as_ref()
        .zip(app.selected)
        .and_then(|(doc, id)| doc.capability_object(id))
    else {
        text(
            v,
            "Assign a template in Spawns first.",
            140.0,
            102.0,
            MUTED,
            60,
        );
        return;
    };
    if let Some(label) = owner_label(app) {
        text(v, &label, 200.0, 85.0, MUTED, 45);
    }
    for (row, kind) in C::ALL
        .into_iter()
        .skip(offset.saturating_mul(ROWS))
        .take(ROWS)
        .enumerate()
    {
        let y = f32::from(u16::try_from(row).unwrap_or_default()).mul_add(13.0, 97.0);
        let exists = kind.record(owner).is_some();
        let label = if exists {
            format!("{} >", title(kind))
        } else {
            title(kind).into()
        };
        button(
            v,
            hits,
            [140.0, y, 169.0, 11.0],
            &label,
            Action::Components(Section::Component(kind).first()),
            exists,
        );
        toggle(app, v, hits, kind, [312.0, y, 68.0, 11.0]);
    }
    pagination(
        v,
        hits,
        Section::Manage,
        offset,
        C::ALL.len().div_ceil(ROWS),
    );
    button(
        v,
        hits,
        [283.0, 182.0, 97.0, 10.0],
        "Typed state >",
        Action::Components(Section::State.first()),
        choices::state_blocked(app).is_none(),
    );
}

pub(super) fn details(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>, kind: C, offset: usize) {
    let Some((doc, id)) = app.document.as_ref().zip(app.selected) else {
        return;
    };
    let Some(item) = doc
        .capability_object(id)
        .and_then(|owner| kind.record(owner))
    else {
        return;
    };
    if let Some(label) = owner_label(app) {
        text(v, &label, 200.0, 85.0, MUTED, 44);
    }
    if kind == C::Material {
        variants(app, v, hits, item, offset);
        return;
    }
    let fields = match kind {
        C::Interactable => fields::identity(),
        C::Health => fields::entity_health(),
        C::Audio => fields::audio(),
        C::Light => fields::lighting(None),
        C::Ai | C::NavAgent | C::LightResponse => fields::ai(),
        C::Carry => fields::carry(),
        C::NpcPistol => fields::npc_pistol(),
        C::Animation
        | C::NavObstacle
        | C::Lifetime
        | C::Steam
        | C::Water
        | C::Fade
        | C::Glow
        | C::Balloon
        | C::Material => fields::effects(kind, item),
    }
    .into_iter()
    .filter(|field| {
        field.target == Target::Component(kind.key())
            && (field.key != "switchable" || matches!(id, ObjectId::Prop(_)))
    })
    .collect::<Vec<_>>();
    form(app, v, hits, &fields, Section::Component(kind), offset);
}

fn variants(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>, material: &Value, index: usize) {
    let Some(entries) = material.get("variants").and_then(Value::as_array) else {
        return;
    };
    let Some(entry) = entries.get(index) else {
        return;
    };
    let current = material.get("current").and_then(Value::as_str);
    let selected = current.is_some() && current == entry.get("name").and_then(Value::as_str);
    for (row, field) in [
        Field::new(
            Target::Component("material"),
            "current",
            "Initial variant",
            Kind::Text,
            "null",
        ),
        Field::new(
            Target::Variant(index),
            "name",
            "Variant name",
            Kind::Text,
            "null",
        ),
        Field::new(
            Target::Variant(index),
            "emission_scale",
            "Emission scale",
            Kind::Number,
            "1.0",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let y = f32::from(u16::try_from(row).unwrap_or_default()).mul_add(13.0, 97.0);
        field_button(app, v, hits, field, [140.0, y, 240.0, 11.0]);
    }
    for (x, label, cmd, enabled) in [
        (140.0, "+ Variant", Command::Add, true),
        (201.0, "Earlier", Command::Move(index, false), index > 0),
        (
            262.0,
            "Later",
            Command::Move(index, true),
            index.saturating_add(1) < entries.len(),
        ),
        (
            323.0,
            "Remove",
            Command::Remove(index),
            entries.len() > 1 && !selected,
        ),
    ] {
        button(
            v,
            hits,
            [x, 139.0, 57.0, 11.0],
            label,
            Action::ComponentVariant(cmd),
            enabled,
        );
    }
    let hint = if selected {
        "Change initial variant before removing this one."
    } else {
        "Auto starts with the first variant in this list."
    };
    text(v, hint, 140.0, 158.0, MUTED, 59);
    pagination(
        v,
        hits,
        Section::Component(C::Material),
        index,
        entries.len(),
    );
    text(
        v,
        &format!("{} / {}", index.saturating_add(1), entries.len()),
        270.0,
        184.0,
        MUTED,
        26,
    );
}
