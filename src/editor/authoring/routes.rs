//! Actor routes edit the ordered draft, including the selected step. Movement
//! admission and path sampling continue to use the engine's route validators.
use super::{App, Draft, Popup, Tool, Value};
use crate::editor::document::ObjectId;
use crate::editor::viewport::Viewport;
use crate::engine::assets::AssetCatalog;
use crate::engine::level::{ComponentDef, LevelDef, PropDef};
use serde_json::json;

fn available(prop: &PropDef) -> bool {
    !prop.solid
        && prop.feltling.is_none()
        && prop.tall_guest.is_none()
        && !prop
            .components
            .iter()
            .any(|component| matches!(component, ComponentDef::Ai(_)))
}

pub(super) fn open_index(app: &App, level: &LevelDef) -> usize {
    if let Some(ObjectId::SpawnPoint(i)) = app.selected
        && let Some(point) = level.spawn_points.get(i)
    {
        return level
            .routes
            .iter()
            .position(|route| route.id == point.id)
            .unwrap_or(level.routes.len());
    }
    let Some(ObjectId::Prop(index)) = app.selected else {
        return 0;
    };
    let ids = level.prop_instance_ids();
    let Some(id) = ids.get(index) else {
        return level.routes.len();
    };
    level
        .routes
        .iter()
        .position(|route| route.id == *id)
        .unwrap_or(level.routes.len())
}

pub(super) fn start(app: &App, level: &LevelDef) -> Result<Value, String> {
    if let Some(ObjectId::SpawnPoint(i)) = app.selected
        && let Some(point) = level.spawn_points.get(i)
    {
        if level.routes.iter().any(|route| route.id == point.id) {
            return Err("Edit the existing spawn route".into());
        }
        return Ok(
            json!({"id":point.id, "loop":false, "steps":[{"step":"move_to","x":point.x,"z":point.z,"speed":0.5_f32}]}),
        );
    }
    let Some(ObjectId::Prop(index)) = app.selected else {
        return Err("Select a non-solid actor or spawn point before creating a route".into());
    };
    let prop = level.props.get(index).ok_or("Select a placed actor")?;
    if !available(prop) {
        return Err("Choose a non-solid actor without AI, Feltling or Tall Guest movement".into());
    }
    let ids = level.prop_instance_ids();
    let id = ids.get(index).ok_or("Missing actor ID")?;
    if level.routes.iter().any(|route| route.id == *id) {
        return Err("This actor already follows a route. Edit it or select another actor.".into());
    }
    Ok(
        json!({"id":id, "loop":false, "steps":[{"step":"move_to","x":prop.x,"z":prop.z,"speed":0.5_f32}]}),
    )
}

fn placed_actor<'a>(
    level: &'a LevelDef,
    id: &str,
) -> Result<crate::engine::entity::RouteOwner<'a>, String> {
    crate::engine::entity::RouteOwner::resolve(
        level,
        &crate::engine::level::LevelSurfaces::new(level),
        &level.prop_instance_ids(),
        id,
    )
    .ok_or_else(|| "Choose an actor or spawn point".to_owned())
}

fn animation_choices(
    viewport: &Viewport,
    catalog: &AssetCatalog,
    actor: &crate::engine::entity::RouteOwner<'_>,
) -> Result<Vec<String>, String> {
    let path = catalog
        .placeable(actor.model)
        .and_then(|entry| entry.model.as_deref())
        .ok_or("This actor has no installed model")?;
    let model = viewport
        .resident_model(path)
        .ok_or("Show this actor and let the scene finish loading before choosing a clip")?;
    let clips = model
        .model
        .animations
        .iter()
        .filter(|clip| !clip.name.trim().is_empty())
        .map(|clip| clip.name.clone())
        .collect::<Vec<_>>();
    if clips.is_empty() {
        return Err("This model has no named animations. Choose another actor or use Wait".into());
    }
    Ok(clips)
}

pub(super) fn check_actor_change(
    level: &LevelDef,
    draft: &Draft,
    viewport: &Viewport,
    catalog: &AssetCatalog,
) -> Result<(), String> {
    if draft.tool != Tool::Route
        || !draft
            .fields
            .iter()
            .any(|(field, _)| field.path.ends_with("/clip"))
    {
        return Ok(());
    }
    let owner = draft
        .fields
        .iter()
        .find(|(field, _)| field.path == "/id")
        .map(|(_, id)| id)
        .ok_or("Choose a route owner")?;
    if level
        .routes
        .get(draft.index)
        .is_some_and(|route| route.id == *owner)
    {
        return Ok(());
    }
    let clips = animation_choices(viewport, catalog, &placed_actor(level, owner)?)?;
    if let Some((_, missing)) = draft
        .fields
        .iter()
        .find(|(field, value)| field.path.ends_with("/clip") && !clips.contains(value))
    {
        return Err(format!(
            "Choose a clip from this actor. {missing} is unavailable on {owner}"
        ));
    }
    Ok(())
}

pub(super) fn choose(
    level: &LevelDef,
    draft: &mut Draft,
    index: usize,
    viewport: &Viewport,
    catalog: &AssetCatalog,
) -> Result<bool, String> {
    if draft.tool != Tool::Route {
        return Ok(false);
    }
    let Some((field, value)) = draft.fields.get(index) else {
        return Ok(false);
    };
    let choices = if field.path == "/id" {
        let used = level
            .routes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != draft.index)
            .map(|(_, route)| route.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        level
            .props
            .iter()
            .zip(level.prop_instance_ids())
            .filter(|(prop, id)| available(prop) && !used.contains(id.as_str()))
            .map(|(_, id)| id)
            .chain(
                level
                    .spawn_points
                    .iter()
                    .filter(|point| !used.contains(point.id.as_str()))
                    .map(|point| point.id.clone()),
            )
            .collect()
    } else if field.path.ends_with("/clip") {
        let owner = draft
            .fields
            .iter()
            .find(|(key, _)| key.path == "/id")
            .map(|(_, id)| id)
            .ok_or("Choose a route owner")?;
        animation_choices(viewport, catalog, &placed_actor(level, owner)?)?
    } else {
        return Ok(false);
    };
    let next = choices
        .iter()
        .position(|id| id == value)
        .map_or(0, |i| i.saturating_add(1));
    let (_, current) = draft
        .fields
        .get_mut(index)
        .ok_or("Choose an actor or clip")?;
    current.clone_from(
        choices
            .get(next)
            .or_else(|| choices.first())
            .ok_or("No available non-solid actor without a movement controller")?,
    );
    draft.active = None;
    draft.preview = false;
    Ok(true)
}

fn step_slot(draft: &Draft) -> Option<usize> {
    draft
        .fields
        .get(draft.native_cursor)?
        .0
        .path
        .strip_prefix("/steps/")?
        .split('/')
        .next()?
        .parse()
        .ok()
}

fn edit_step(steps: &mut Vec<Value>, index: usize, operation: &str) -> Result<usize, String> {
    if index >= steps.len() {
        return Err("Select an existing route step".into());
    }
    if operation == "remove" {
        if steps.len() == 1 {
            return Err("Keep one route step, or delete the route".into());
        }
        drop(steps.remove(index));
        return Ok(index.min(steps.len().saturating_sub(1)));
    }
    let destination = if operation == "up" {
        index.checked_sub(1).ok_or("This is the first step")?
    } else {
        index
            .checked_add(1)
            .filter(|slot| *slot < steps.len())
            .ok_or("This is the last step")?
    };
    steps.swap(index, destination);
    Ok(destination)
}

fn append_step(
    steps: &mut Vec<Value>,
    operation: &str,
    actor: &crate::engine::entity::RouteOwner<'_>,
    viewport: &Viewport,
    catalog: &AssetCatalog,
) -> Result<usize, String> {
    if steps.len() >= crate::engine::level::MAX_ROUTE_STEPS {
        return Err("Route step limit reached".into());
    }
    let step = match operation {
        "move" => {
            let last = steps
                .iter()
                .rev()
                .find(|item| item.get("step").and_then(Value::as_str) == Some("move_to"));
            let coordinate = |key: &str, default: f32| {
                last.and_then(|value| value.get(key))
                    .cloned()
                    .unwrap_or_else(|| Value::from(default))
            };
            json!({"step":"move_to","x":coordinate("x",actor.position.x),"z":coordinate("z",actor.position.z),"speed":0.5_f32})
        }
        "wait" => json!({"step":"wait","seconds":1_f32}),
        "face" => json!({"step":"face","yaw_degrees":actor.yaw}),
        "play" => {
            let clips = animation_choices(viewport, catalog, actor)?;
            let clip = clips.first().ok_or("No available animations")?;
            json!({"step":"play","clip":clip,"seconds":1_f32,"loop":false})
        }
        _ => return Err("Choose Move, Face, Wait or Play".into()),
    };
    steps.push(step);
    Ok(steps.len().saturating_sub(1))
}

impl App {
    pub(super) fn edit_authoring_route(&mut self, operation: &str) -> Result<(), String> {
        let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
            return Ok(());
        };
        if draft.tool != Tool::Route {
            return Err("Open an actor route first".into());
        }
        let level = self
            .document
            .as_ref()
            .ok_or("Open a project first")?
            .level();
        let mut record = draft.record()?;
        let id = record
            .get("id")
            .and_then(Value::as_str)
            .ok_or("Choose an actor")?;
        let actor = placed_actor(level, id)?;
        let steps = record
            .get_mut("steps")
            .and_then(Value::as_array_mut)
            .ok_or("Open a route first")?;
        let focus = if matches!(operation, "up" | "down" | "remove") {
            edit_step(
                steps,
                step_slot(draft).ok_or("Select a step field first")?,
                operation,
            )?
        } else {
            append_step(steps, operation, &actor, &self.viewport, &self.catalog)?
        };
        draft.replace_record(record);
        let prefix = format!("/steps/{focus}/");
        draft.native_cursor = draft
            .fields
            .iter()
            .position(|(field, _)| field.path.starts_with(&prefix))
            .unwrap_or(0);
        draft.page = draft.native_cursor / 6;
        Ok(())
    }
}
