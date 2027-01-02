//! A stable command can address many rows. Prefer the authored resource or
//! session handle and only use an ordinal for fields local to a named draft.
use super::{Action as A, App, Hit};
use crate::editor::document::{ObjectId, components::Target, mounting};
use crate::editor::{
    authoring, tools::behavior, tools::cinematics, tools::construction, tools::ducts,
    tools::elevators, tools::flicker, tools::lighting, tools::reuse, tools::signs,
    tools::templates,
};
use crate::engine::level::{OpeningShape, zombie_horde::ExteriorSide};

pub(in crate::editor) fn object_target(app: &App, id: ObjectId) -> Option<String> {
    let handle = app.document.as_ref()?.handle(id)?.serial();
    Some(format!("{}:{handle}", id.collection().0))
}

impl authoring::Draft {
    /// Paging records can change the active form without changing the scene
    /// selection. A new nested record still belongs to its original carrier.
    pub(in crate::editor) fn control_target(&self, app: &App) -> Option<String> {
        let tool = tool_name(self.tool);
        if let Some(handle) = self.target_handle() {
            return Some(format!("{tool}:{}", handle.serial()));
        }
        if let Some(owner) = self.carrier() {
            return Some(format!("{tool}:new/{}", object_target(app, owner)?));
        }
        Some(format!("{tool}:new"))
    }
}

impl App {
    pub(in crate::editor) fn elevator_target(&self, index: usize) -> Option<String> {
        let handle = self
            .document
            .as_ref()?
            .form_handle("elevators", None, index)?;
        Some(format!("elevator:{}", handle.serial()))
    }
}

impl Hit {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only parameterized commands need a target in addition to their semantic name."
    )]
    pub(in crate::editor) fn target(&self, app: &App) -> Option<String> {
        let target = match self.action {
            A::Physical(command) => return command.target(app),
            A::ScriptScope(command) => return command.target(app),
            A::PropHunt(command) => return command.target(app),
            A::Logic(command) => {
                let Some(crate::editor::Popup::Logic(draft)) = &app.popup else {
                    return None;
                };
                return draft.target(command);
            }
            A::Author(authoring::Command::Section(section)) => section.name().into(),
            A::ProjectInput | A::ProjectApply => return project_field(app),
            A::Select(id) => return object_target(app, id),
            A::Lighting(lighting::Command::Fixture(i)) => {
                return object_target(app, ObjectId::Light(i));
            }
            A::Lighting(lighting::Command::Switch(i)) | A::SelectHordeRewardSwitch(i) => {
                return object_target(app, ObjectId::Prop(i));
            }
            A::Author(authoring::Command::ToggleWall(i)) => {
                let axes = app.document.as_ref()?.level().walls.len();
                let id = i
                    .checked_sub(axes)
                    .map_or(ObjectId::Wall(i), ObjectId::WallSegment);
                return object_target(app, id);
            }
            A::ProjectSelect(i) => app.document.as_ref()?.level_ids().nth(i)?.to_owned(),
            A::BuildLevel(i) => app.build_status.rows.get(i)?.0.clone(),
            A::ScriptOpen(i) => app.document.as_ref()?.script_paths().get(i)?.clone(),
            A::ScriptHandler(i) => {
                let Some(crate::editor::Popup::ScriptHandlers {
                    path,
                    names,
                    target,
                    page: _,
                }) = &app.popup
                else {
                    return None;
                };
                format!("{path}#{}:{}", names.get(i)?, target.label())
            }
            A::ApplyGameModePreset(_) => self.label.clone(),
            A::GameChoose(choice, i) => app.gameplay_choices(choice).get(i)?.clone(),
            A::PreviewSound(i) => app.sound_cues.get(i)?.clone(),
            A::DockChoose(i) | A::ChooseAsset(i) | A::TrimFinish(i) => {
                app.browser_page()?.0.get(i)?.clone()
            }
            A::Asset(_) => app.chosen_asset()?.to_owned(),
            A::Author(
                authoring::Command::NativeList(name) | authoring::Command::RouteStep(name),
            ) => name.into(),
            A::SetHordeReward(reward) => reward
                .map_or("none", crate::engine::level::zombie_horde::Reward::name)
                .into(),
            A::WallSideMaterials(side) => side.key().into(),
            A::Field(i) | A::Nudge(i, _) => field_name(app.selected, i),
            A::NumberApply | A::NumberCancel => {
                let Some(crate::editor::Popup::Number {
                    field,
                    value: _,
                    touched: _,
                    error: _,
                }) = &app.popup
                else {
                    return None;
                };
                field_name(app.selected, *field)
            }
            A::TransformField(i) => field_name(
                app.selected,
                match i {
                    7 => 11,
                    8 => 12,
                    _ => i,
                },
            ),
            A::Author(authoring::Command::Open(tool) | authoring::Command::Create(tool)) => {
                tool_name(tool).into()
            }
            A::Behavior(behavior::Command::Add(block)) => block.title().into(),
            A::Behavior(behavior::Command::Response(i)) => i.to_string(),
            A::Place(
                construction::Tool::ArchedOpening(shape) | construction::Tool::ArchedPassage(shape),
            ) => match shape {
                OpeningShape::Rectangle => "rectangle",
                OpeningShape::Arch => "arch",
                OpeningShape::FloorArch => "floor-arch",
            }
            .into(),
            A::MountTarget(surface) => match surface {
                mounting::Target::Floor => "floor",
                mounting::Target::Wall => "wall",
                mounting::Target::BackWall => "back-wall",
                mounting::Target::Ceiling => "ceiling",
            }
            .into(),
            _ => return self.component_target(app),
        };
        Some(target)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Non-component payloads are resolved by the list target selector."
    )]
    fn component_target(&self, app: &App) -> Option<String> {
        use crate::editor::document::components::VariantCommand;
        Some(match self.action {
            A::Components(page) => page.target(),
            A::ComponentField(field) => format!("{}.{}", component(field.target), field.key),
            A::ComponentApply => {
                let field = if let Some(crate::editor::Popup::ComponentText {
                    field,
                    value: _,
                    page: _,
                    error: _,
                }) = &app.popup
                {
                    *field
                } else {
                    app.component_selection.picker.as_ref()?.field
                };
                format!("{}.{}", component(field.target), field.key)
            }
            A::ComponentChoose(i) => {
                let picker = app.component_selection.picker.as_ref()?;
                format!(
                    "{}.{}:{}",
                    component(picker.field.target),
                    picker.field.key,
                    picker.target(i)?
                )
            }
            A::ComponentAdd(kind) | A::ComponentRemove(kind) => kind.key().into(),
            A::ComponentVariant(VariantCommand::Remove(index) | VariantCommand::Move(index, _)) => {
                index.to_string()
            }
            _ => return self.list_target(app),
        })
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only list, nested sequence and horde opening controls carry a row target."
    )]
    fn list_target(&self, app: &App) -> Option<String> {
        let target = match self.action {
            A::Spawn(command) => {
                let Some(crate::editor::Popup::Spawns(draft)) = &app.popup else {
                    return None;
                };
                return draft.target(command);
            }
            A::Cinematic(cinematics::Command::Add(i)) => {
                ["move", "follow", "orbit", "wait", "script"]
                    .get(usize::from(i))?
                    .to_string()
            }
            A::Cinematic(cinematics::Command::Field(i)) => {
                return app.cinematics.as_ref()?.field_target(i);
            }
            A::Reuse(reuse::Command::Field(i)) => reuse::FIELDS.get(i)?.0.into(),
            A::Flicker(flicker::Command::Field(i)) => flicker::FIELDS.get(i)?.0.into(),
            A::Template(templates::Command::Field(i)) => templates::FIELDS.get(i)?.0.into(),
            A::Layer(i)
            | A::StateRemove(i)
            | A::ConditionChoose(i)
            | A::ConditionRemove(i)
            | A::AttachedLightRemove(i)
            | A::RemoveTriggerStep(i)
            | A::RemoveHordeSpawn(i)
            | A::Sign(signs::Command::Artwork(i))
            | A::Flicker(flicker::Command::GlowPreset(i))
            | A::Duct(ducts::Command::Face(i))
            | A::Reuse(reuse::Command::Tab(i) | reuse::Command::Category(i))
            | A::Behavior(behavior::Command::Location(i))
            | A::Cinematic(cinematics::Command::Sequence(i) | cinematics::Command::Row(i))
            | A::Template(templates::Command::Pick(i)) => i.to_string(),
            A::Behavior(behavior::Command::Row(i)) => {
                app.behavior.as_ref()?.rows().get(i)?.path.clone()
            }
            A::Behavior(behavior::Command::ResetField(i) | behavior::Command::Field(i)) => {
                app.behavior.as_ref()?.fields().get(i)?.path.clone()
            }
            A::Behavior(behavior::Command::Choice(i)) => {
                let choices = app.behavior.as_ref()?.choices.as_ref()?;
                format!("{}:{}", choices.path, choices.values.get(i)?)
            }
            A::Author(
                authoring::Command::Field(i)
                | authoring::Command::Reset(i)
                | authoring::Command::Cycle(i),
            ) => {
                let Some(crate::editor::Popup::AuthoringForm(draft)) = &app.popup else {
                    return None;
                };
                draft.field_info(i)?.0.into()
            }
            A::Author(authoring::Command::EditElevator(i))
            | A::Elevator(elevators::Command::Select(i)) => {
                return app.elevator_target(i);
            }
            A::Author(_) => {
                let Some(crate::editor::Popup::AuthoringForm(draft)) = &app.popup else {
                    return None;
                };
                return draft.control_target(app);
            }
            A::Place(construction::Tool::HordeSpawn {
                wall,
                opening,
                spawn,
            }) => format!(
                "{}/{}",
                opening_target(app, wall, opening)?,
                spawn.map_or_else(|| "new".into(), |i| i.to_string())
            ),
            A::SetHordeWindow {
                wall,
                opening,
                exterior,
            } => {
                let side = match exterior {
                    None => "none",
                    Some(ExteriorSide::Min) => "min",
                    Some(ExteriorSide::Max) => "max",
                };
                format!("{}/{side}", opening_target(app, wall, opening)?)
            }
            A::SetHordeBoardCount {
                wall,
                opening,
                count,
            } => format!("{}/{count}", opening_target(app, wall, opening)?),
            A::LinkHordeSpawn {
                spawn,
                wall,
                opening,
            } => format!("{spawn}/{}", opening_target(app, wall, opening)?),
            A::HordeSpawnWindows { spawn, page } => format!(
                "{}/{page}",
                spawn.map_or_else(|| "new".into(), |i| i.to_string())
            ),
            _ => return None,
        };
        Some(target)
    }
}

fn project_field(app: &App) -> Option<String> {
    let crate::editor::Popup::ProjectText {
        field,
        value: _,
        error: _,
    } = app.popup.as_ref()?
    else {
        return None;
    };
    Some(A::ProjectField(*field).command().to_string())
}

fn opening_target(app: &App, wall: usize, opening: usize) -> Option<String> {
    let handle = app
        .document
        .as_ref()?
        .form_handle("openings", Some(wall), opening)?;
    Some(format!("opening:{}", handle.serial()))
}

fn field_name(selected: Option<ObjectId>, i: usize) -> String {
    if let Some(edge) = crate::editor::document::room_resize::Edge::from_field(i) {
        return edge.target().into();
    }
    if let Some((setting, _)) = crate::editor::actions::gameplay::number_setting(i) {
        return A::GameSetting(setting).command().into();
    }
    let directed = matches!(selected, Some(ObjectId::WallSegment(_)));
    match i {
        3 if matches!(selected, Some(ObjectId::Prop(_))) => "scale",
        3 if matches!(selected, Some(ObjectId::Pillar(_))) => "diameter",
        4 if matches!(selected, Some(ObjectId::Ramp(_))) => "rise",
        5 if matches!(selected, Some(ObjectId::Door(_))) => "thickness",
        6 if matches!(selected, Some(ObjectId::Decal(_))) => "spin",
        6 if matches!(selected, Some(ObjectId::Ramp(_))) => "turn",
        3 if directed => "length",
        5 if directed => "thickness",
        6 if directed => "heading",
        0 => "x",
        1 => "y",
        2 => "z",
        3 => "width",
        4 => "height",
        5 => "depth",
        6 => "yaw",
        7 => "opening-x",
        8 => "opening-z",
        9 => "opening-width",
        10 => "opening-depth",
        11 => "pitch",
        12 => "roll",
        crate::editor::tools::escalators::LENGTH_FIELD => "escalator-length",
        crate::editor::document::wall_edit::SPLIT_FIELD => "wall-split",
        crate::editor::actions::CHIMNEY_HEIGHT_FIELD => "chimney-height",
        27 => "arch-at",
        28 => "floor-arch-at",
        29 => "doorway-at",
        30 => "door-at",
        _ => return i.to_string(),
    }
    .into()
}

fn component(target: Target) -> String {
    match target {
        Target::Identity => "identity",
        Target::Map => "map",
        Target::MapPresentation => "map-presentation",
        Target::Health => "health",
        Target::Tools => "tools",
        Target::GameMode => "game-mode",
        Target::ZombieHorde => "zombie-horde",
        Target::HordeReward => "horde-reward",
        Target::Spawn => "spawn",
        Target::Defaults => "defaults",
        Target::Presentation => "presentation",
        Target::Fog => "fog",
        Target::Object => "object",
        Target::Physics => "physics",
        Target::Filter => "filter",
        Target::Component(kind) => kind,
        Target::Variant(i) => return format!("material.variants.{i}"),
        Target::State(i) => return format!("state.{i}"),
        Target::NewState => "state.new",
        Target::Light(i) => return format!("light.{i}"),
        Target::Binding(i) => return format!("binding.{i}"),
        Target::Condition(i, j) => return format!("binding.{i}.condition.{j}"),
    }
    .into()
}

pub(in crate::editor) const fn tool_name(tool: authoring::Tool) -> &'static str {
    use authoring::Tool as T;
    match tool {
        T::Wall => "wall",
        T::Detail(detail) => detail.name(),
        T::Light => "light",
        T::Shaft => "shaft",
        T::Feltling => "feltling",
        T::TallGuest => "tall-guest",
        T::Elevator => "elevator",
        T::Recess => "recess",
        T::Surround => "surround",
        T::Glazing => "glazing",
        T::EmptyWindow => "window",
        T::RailPath => "rail-path",
        T::Tunnel => "tunnel",
        T::Column => "column",
        T::Pillar => "pillar",
        T::ArcWall => "arc-wall",
        T::WallTrim => "wall-trim",
        T::WallSegment => "wall-endpoints",
        T::Room => "room",
        T::Deck => "deck",
        T::Ramp => "ramp",
        T::Stairs => "stairs",
        T::Rail => "railing",
        T::Water => "water",
        T::Sky => "sky",
        T::Weather => "weather",
        T::Sun => "sun",
        T::Ceiling => "ceiling",
        T::AcousticMaterial => "acoustic-material",
        T::LocalFloor => "local-floor",
        T::GlobalPatch => "global-patch",
        T::GlobalRegion => "global-region",
        T::Route => "route",
        T::Logic => "logic",
        T::Connection => "connection",
        T::Arrival => "arrival",
    }
}
