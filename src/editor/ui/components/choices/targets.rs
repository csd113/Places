//! Pistol policies name instances, never asset IDs or spawn templates.
use super::{Item, ObjectId};
use crate::editor::document::behavior::visit_named_spawns;
use crate::engine::level::{ComponentDef, LevelDef};
use std::collections::BTreeMap;

fn has_ai(components: &[ComponentDef]) -> bool {
    components
        .iter()
        .any(|component| matches!(component, ComponentDef::Ai(_)))
}

fn target_id(id: &str) -> bool {
    !matches!(id, "player" | "player:avatar:local")
        && id.len() <= 128
        && crate::engine::assets::is_valid_asset_id(id)
}

pub(super) fn choices(
    level: &LevelDef,
    shooter: Option<ObjectId>,
    selected: &[String],
) -> Vec<Item> {
    let mut targets = BTreeMap::new();
    for (index, (prop, id)) in level
        .props
        .iter()
        .zip(level.prop_instance_ids())
        .enumerate()
    {
        if shooter != Some(ObjectId::Prop(index))
            && !prop.shadow_only
            && prop.physics.is_none()
            && has_ai(&prop.components)
            && target_id(&id)
        {
            drop(targets.insert(id.clone(), Item::named(&id)));
        }
    }
    visit_named_spawns(level, |id, template| {
        if target_id(id) && !template.shadow_only && has_ai(&template.components) {
            let _entry = targets.entry(id.into()).or_insert_with(|| Item {
                id: id.into(),
                label: format!("{id} / named spawn"),
                terms: format!("named spawn {}", id.to_lowercase()),
            });
        }
    });
    // Preserve dynamic references even when their source is no longer
    // statically discoverable. Only an explicit deselection removes one.
    for id in selected {
        let _entry = targets.entry(id.clone()).or_insert_with(|| Item {
            id: id.clone(),
            label: format!("{id} / unresolved"),
            terms: format!("unresolved {}", id.to_lowercase()),
        });
    }
    targets.into_values().collect()
}
