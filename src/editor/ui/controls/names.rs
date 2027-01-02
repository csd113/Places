//! Stable command names. Each entry binds an internal command to its public
//! spelling and optional keyboard hint. Region and target live outside the key.
use super::Action as A;
use crate::editor::actions::gameplay::GameplayChoice;
use crate::editor::document::components::VariantCommand;
use crate::editor::document::{GameplaySetting, ObjectKind};
use crate::editor::{
    actions::assets::Operation,
    authoring, projects,
    tools::behavior,
    tools::cinematics,
    tools::construction,
    tools::ducts,
    tools::elevators,
    tools::escalators,
    tools::flicker,
    tools::lighting,
    tools::reuse,
    tools::signs,
    tools::templates,
    ui::dock::{Catalog, Tab},
};

struct Name {
    key: &'static str,
    shortcut: Option<&'static str>,
}

impl Name {
    const fn new(key: &'static str) -> Self {
        Self {
            key,
            shortcut: None,
        }
    }

    const fn with_key(self, shortcut: &'static str) -> Self {
        Self {
            key: self.key,
            shortcut: Some(shortcut),
        }
    }
}

// Keep the table exhaustive. A new action needs an intentional public name,
// even when it has no keyboard shortcut.
macro_rules! commands {
    ($($action:pat => $key:expr $(, $shortcut:literal)?;)+) => {
        impl A {
            const fn name(self) -> Name {
                match self {
                    $($action => Name::new($key)$(.with_key($shortcut))?,)+
                }
            }
        }
    };
}

impl A {
    pub(in crate::editor) const fn command(self) -> &'static str {
        self.name().key
    }

    pub(in crate::editor) const fn shortcut(self) -> Option<&'static str> {
        self.name().shortcut
    }
}

commands! {
    A::Workspace => "commands.open", "Cmd/Ctrl K";
    A::CommandSearch => "commands.search";
    A::CommandPage(false) => "commands.previous";
    A::CommandPage(true) => "commands.next";
    A::Help => "help";
    A::DockTab(Tab::Build) => "tab.build";
    A::DockTab(Tab::Assets) => "tab.assets";
    A::DockTab(Tab::Lighting) => "tab.lighting";
    A::DockCatalog(Catalog::Models) => "catalog.props";
    A::DockCatalog(Catalog::Materials) => "catalog.surfaces";
    A::DockCatalog(Catalog::Fixtures) => "catalog.fixtures";
    A::DockCatalog(Catalog::Doors) => "catalog.doors";
    A::DockChoose(_) | A::ChooseAsset(_) => "catalog.choose";
    A::Asset(Operation::Place) => "catalog.place";
    A::Asset(Operation::Apply) => "catalog.apply";
    A::Asset(Operation::Replace) => "catalog.replace";
    A::BrowserSearch => "catalog.search";
    A::Sign(command) => sign(command);
    A::Place(tool) => place(tool);
    A::ChainWalls => "wall.chain";
    A::CancelPlacement => "placement.cancel", "Esc";
    A::ApplyPlacement => "placement.apply";
    A::Layers => "layers.open";
    A::Layer(_) => "layers.visibility";
    A::Isolate => "layers.isolate";
    A::ShowAll => "layers.show-all";
    A::Lock => "selection.lock";
    A::ThumbnailSize => "catalog.tile-size";
    A::Flicker(command) => flicker_key(command);
    A::Lighting(command) => lighting_key(command);
    A::Duct(command) => duct(command);
    A::Reuse(command) => reuse_key(command);
    A::Author(command) => author(command);
    A::TrimFinish(_) => "trim.choose";
    A::Elevator(command) => elevator(command);
    A::Escalator(command) => escalator(command);
    A::Project => "project.open";
    A::ProjectField(field) => project(field);
    A::ProjectApply => "project.apply";
    A::ProjectInput => "project.input";
    A::ProjectEntry => "project.entry";
    A::ProjectMenuEntryOnly => "project.entry-only";
    A::MapCrosshair => "map.crosshair";
    A::MapSaving => "map.saving";
    A::AddCheckpoint => "checkpoint.add";
    A::TriggerCheckpoint => "checkpoint.trigger";
    A::Thumbnail => "thumbnail.open";
    A::ThumbnailChoose => "thumbnail.choose";
    A::ThumbnailRemove => "thumbnail.remove";
    A::ProjectMembers => "project.levels";
    A::ProjectFilter => "project.find-level";
    A::ProjectPage(false) => "project.previous-levels";
    A::ProjectPage(true) => "project.next-levels";
    A::ProjectSelect(_) => "project.switch";
    A::ProjectCheck => "project.check";
    A::PlayExport => "export.play";
    A::ExportFolder => "export.reveal";
    A::BuildDetails => "build.details";
    A::CopyBuildError => "build.copy-error";
    A::ExportBuildLog => "build.export-log";
    A::OperationDetails => "operation.details";
    A::OperationPage(false) => "operation.previous";
    A::OperationPage(true) => "operation.next";
    A::OperationDismiss => "operation.dismiss";
    A::Scripts => "scripts.open";
    A::Behavior(command) => behavior_key(command);
    A::Cinematic(command) => cinematic(command);
    A::Template(command) => template(command);
    A::ScriptNew => "scripts.new";
    A::ScriptOpen(_) => "scripts.edit";
    A::ScriptScope(command) => command.id();
    A::ScriptPage(false) => "scripts.previous";
    A::ScriptPage(true) => "scripts.next";
    A::ScriptCheck => "scripts.check";
    A::ScriptDiagnostics => "scripts.diagnostics";
    A::ScriptLink => "scripts.link";
    A::ScriptHandler(_) => "scripts.handler";
    A::Capture => "capture", "F12";
    A::Navigation => "navigation.open";
    A::NavBake => "navigation.prepare";
    A::CancelNavigation => "navigation.cancel";
    A::NavAgent(false) => "navigation.previous-agent";
    A::NavAgent(true) => "navigation.next-agent";
    A::NavPick(false) => "navigation.start";
    A::NavPick(true) => "navigation.goal";
    A::NavUseAgent => "navigation.use-agent";
    A::NavCoverage => "navigation.coverage";
    A::NavSlice(false) => "navigation.below";
    A::NavSlice(true) => "navigation.above";
    A::NavAllFloors => "navigation.all-floors";
    A::NavClear => "navigation.clear";
    A::Create => "object.create";
    A::OpenPhysicsProp => "physics.open";
    A::TogglePhysicsPropLock => "physics.lock";
    A::TogglePhysicsPropPickup => "physics.pickup";
    A::TogglePhysicsPropNpcOnly => "physics.npc-only";
    A::PlacePhysicsProp => "physics.place";
    A::Gameplay => "gameplay.open";
    A::GameplayActions => "gameplay.actions";
    A::Components(_) => "components.open";
    A::PropHunt(command) => command.key();
    A::SaveGameModePreset => "modes.save";
    A::ApplyGameModePreset(_) => "modes.apply";
    A::NewGameMode => "modes.new";
    A::SetZombieHorde(false) => "horde.disable";
    A::SetZombieHorde(true) => "horde.enable";
    A::AddHordeRewardSwitch => "horde.add-reward";
    A::SelectHordeRewardSwitch(_) => "horde.select-reward";
    A::SetHordeReward(_) => "horde.reward";
    A::SetHordeWindow { wall: _, opening: _, exterior: _ } => "horde.window";
    A::SetHordeBoardCount { wall: _, opening: _, count: _ } => "horde.boards";
    A::HordeSpawnWindows { spawn: _, page: _ } => "horde.spawn-windows";
    A::LinkHordeSpawn { spawn: _, wall: _, opening: _ } => "horde.link";
    A::RemoveHordeSpawn(_) => "horde.remove";
    A::ComponentField(_) => "component.field";
    A::ComponentChoose(_) => "component.choose";
    A::ComponentChoicePage(false) => "component.previous-choices";
    A::ComponentChoicePage(true) => "component.next-choices";
    A::ComponentApply => "component.apply";
    A::ComponentAdd(_) => "component.add";
    A::ComponentRemove(_) => "component.remove";
    A::ComponentVariant(VariantCommand::Add) => "material.variant.add";
    A::ComponentVariant(VariantCommand::Move(_, false)) => "material.variant.up";
    A::ComponentVariant(VariantCommand::Move(_, true)) => "material.variant.down";
    A::ComponentVariant(VariantCommand::Remove(_)) => "material.variant.remove";
    A::StateAdd => "state.add";
    A::StateRemove(_) => "state.remove";
    A::BindingSelect(false) => "binding.previous";
    A::BindingSelect(true) => "binding.next";
    A::BindingNew => "binding.new";
    A::BindingRemove => "binding.remove";
    A::ConditionChoose(_) => "condition.choose";
    A::ConditionRemove(_) => "condition.remove";
    A::CatalogFixedShape => "physics.catalog-shape";
    A::AttachedLightAdd => "light.attach";
    A::AttachedLightRemove(_) => "light.detach";
    A::GamePick(choice) => game_pick(choice);
    A::GameChoose(_, _) => "gameplay.choose";
    A::GameSetting(setting) => game_setting(setting);
    A::EmitterClock => "sound.clock";
    A::EmitterReset => "sound.reset-range";
    A::RemoveTriggerStep(_) => "trigger.remove-step";
    A::EnvironmentPreview => "view.lighting";
    A::PreviewQuality => "view.quality";
    A::MountSurface => "selection.mount";
    A::MountTarget(_) => "mount.target";
    A::MountApply => "mount.apply";
    A::ToggleFeltlingElf => "feltling.elf";
    A::ToggleLightMount => "light.mount";
    A::IgnoreFinding => "safety.ignore";
    A::ClearFindingIgnore => "safety.unignore";
    A::IgnoredFindings => "safety.ignored";
    A::New => "map.new", "Cmd/Ctrl N";
    A::Open => "map.open", "Cmd/Ctrl O";
    A::OpenProjectFolder => "project.choose-folder";
    A::OpenMapFile => "map.choose-file";
    A::OpenMapFolder => "map.reveal";
    A::Save => "map.save", "Cmd/Ctrl S";
    A::Undo => "history.undo", "Cmd/Ctrl Z";
    A::Redo => "history.redo", "Cmd/Ctrl Shift Z or Cmd/Ctrl Y";
    A::CheckSavedLevels => "build.check-members";
    A::BuildLevel(_) => "build.member";
    A::CancelLevelCheck => "build.cancel-check";
    A::Build => "build.map", "Cmd/Ctrl B";
    A::Play => "test.map", "Cmd/Ctrl P";
    A::PlayOptions => "test.options";
    A::PlayCamera => "test.camera", "Cmd/Ctrl Shift P";
    A::PlayFloor => "test.floor";
    A::PlayerPick => "player.pick";
    A::PlayerFace => "player.face";
    A::Spawns => "spawns.open";
    A::Spawn(command) => spawn(command);
    A::Cancel => "job.cancel";
    A::Stop => "test.stop", "Esc";
    A::Add(kind) => add(kind);
    A::StairWizard => "stairs.open";
    A::StairFloor(false) => "stairs.lower";
    A::StairFloor(true) => "stairs.upper";
    A::StairAddUpper => "stairs.add-upper";
    A::StairPreview => "stairs.preview";
    A::StairApply => "stairs.apply";
    A::Geometry => "geometry.open";
    A::Arches => "arches.open";
    A::Shape => "room.shape";
    A::CutOpening => "room.cut";
    A::UpperFloor => "room.upper-floor";
    A::Safety => "safety.check";
    A::Finding(false) => "safety.previous";
    A::Finding(true) => "safety.next";
    A::PreviewFix => "safety.preview";
    A::ChooseFix => "safety.choose";
    A::PreviewGroup => "safety.preview-group";
    A::CancelSafety => "safety.cancel";
    A::CancelFix => "safety.discard";
    A::ApplyFix => "safety.apply";
    A::InspectFinding => "safety.inspect";
    A::Select(_) => "scene.select";
    A::SelectRooms => "room.select";
    A::RoomPage(false) => "room.previous";
    A::RoomPage(true) => "room.next";
    A::PerimeterWalls => "room.perimeter";
    A::SceneSearch => "scene.search";
    A::ScenePage(false) => "scene.previous";
    A::ScenePage(true) => "scene.next";
    A::PreviewSound(_) => "sound.preview";
    A::StopPreviewSound => "sound.stop";
    A::Duplicate => "selection.duplicate", "Cmd/Ctrl D";
    A::Delete => "selection.delete", "Delete";
    A::Focus => "view.frame", "F";
    A::Grid => "view.grid";
    A::Mode => "workspace.mode", "Cmd/Ctrl Shift M";
    A::Snap => "view.snap";
    A::Step => "view.step";
    A::Field(_) => "selection.field";
    A::NumberApply => "number.apply", "Enter";
    A::NumberCancel => "number.cancel", "Esc";
    A::Transform => "transform.open";
    A::TransformField(_) => "transform.field";
    A::TransformEdit => "transform.edit";
    A::TransformPreview => "transform.preview";
    A::TransformApply => "transform.apply";
    A::Physical(command) => command.id();
    A::Logic(command) => logic(command);
    A::Nudge(0, false) => "selection.decrease", "Left";
    A::Nudge(0, true) => "selection.increase", "Right";
    A::Nudge(1, false) => "selection.decrease", "Page Down";
    A::Nudge(1, true) => "selection.increase", "Page Up";
    A::Nudge(2, false) => "selection.decrease", "Up";
    A::Nudge(2, true) => "selection.increase", "Down";
    A::Nudge(3, false) => "selection.decrease", "-";
    A::Nudge(3, true) => "selection.increase", "+";
    A::Nudge(6, true) => "selection.increase", "R";
    A::Nudge(_, false) => "selection.decrease";
    A::Nudge(_, true) => "selection.increase";
    A::Assets => "catalog.models";
    A::BrowserTheme => "catalog.theme";
    A::MaterialTarget => "surface.target";
    A::DoorAssets => "catalog.door-styles";
    A::Materials => "catalog.materials";
    A::WallSideMaterials(_) => "surface.wall-face";
    A::ResetWallSideMaterial => "surface.inherit";
    A::Page(false) => "page.previous";
    A::Page(true) => "page.next";
    A::ClosePopup => "close", "Esc";
    A::ConfirmSave => "confirm.save";
    A::ConfirmDiscard => "confirm.discard";
    A::ConfirmCancel => "confirm.cancel";
}

const fn add(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Room => "add.room",
        ObjectKind::Wall => "add.wall",
        ObjectKind::Prop => "add.prop",
        ObjectKind::Ramp => "add.ramp",
        ObjectKind::FloorRegion => "add.floor-region",
        ObjectKind::Light => "add.light",
        ObjectKind::Audio => "add.sound",
        ObjectKind::Entity => "add.entity",
        ObjectKind::Door => "add.door",
        ObjectKind::Trigger => "add.trigger",
        ObjectKind::FogRegion => "add.fog-region",
        ObjectKind::GroundFog => "add.ground-fog",
        ObjectKind::SpawnPoint => "add.spawn",
    }
}

const fn place(tool: construction::Tool) -> &'static str {
    use construction::Tool;
    match tool {
        Tool::Tunnel => "place.tunnel",
        Tool::RailPath => "place.railing",
        Tool::Wall => "place.wall",
        Tool::Doorway => "place.doorway",
        Tool::ArchedOpening(_) => "place.arched-opening",
        Tool::ArchedPassage(_) => "place.arched-passage",
        Tool::Door => "place.door",
        Tool::Light => "place.light",
        Tool::Prop => "place.prop",
        Tool::WallSign => "place.sign",
        Tool::ElectricalPanel => "place.panel",
        Tool::HordeSpawn {
            wall: _,
            opening: _,
            spawn: _,
        } => "place.horde-spawn",
    }
}

const fn project(field: projects::Field) -> &'static str {
    use projects::Field;
    match field {
        Field::LevelTitle => "project.level-title",
        Field::LevelDescription => "project.level-description",
        Field::Name => "project.name",
        Field::Author => "project.author",
        Field::Version => "project.version",
        Field::Description => "project.description",
        Field::Thumbnail => "project.thumbnail",
        Field::NewMap => "project.new-map",
        Field::AddLevel => "project.add-level",
        Field::Export => "project.export",
        Field::Import => "project.import",
        Field::ImportJson => "project.import-level",
        Field::OpenFilePath => "project.open-path",
        Field::JsonDestination => "project.level-destination",
        Field::Destination => "project.destination",
        Field::Transitions => "project.transitions",
    }
}

const fn game_pick(choice: GameplayChoice) -> &'static str {
    match choice {
        GameplayChoice::NewEntity => "choose.new-entity",
        GameplayChoice::NewSound => "choose.new-sound",
        GameplayChoice::NewSpawn => "choose.new-spawn",
        GameplayChoice::Fixture => "choose.fixture",
        GameplayChoice::Sound => "choose.sound",
        GameplayChoice::EntityModel => "choose.model",
        GameplayChoice::EntityBehavior => "choose.behavior",
        GameplayChoice::CharacterAppearance => "choose.appearance",
        GameplayChoice::SpawnTemplate => "choose.spawn-template",
        GameplayChoice::Filter => "choose.filter",
        GameplayChoice::SoundAction => "choose.sound-action",
        GameplayChoice::DoorAction => "choose.door-action",
        GameplayChoice::MechanismAction => "choose.mechanism-action",
        GameplayChoice::SpawnAction => "choose.spawn-action",
        GameplayChoice::PhysicsAction => "choose.physics-action",
        GameplayChoice::TransitionAction => "choose.transition-action",
        GameplayChoice::HealthKitAction => "choose.health-kit-action",
    }
}

const fn game_setting(setting: GameplaySetting) -> &'static str {
    use GameplaySetting as S;
    match setting {
        S::Brightness => "light.power",
        S::Range => "light.range",
        S::Red => "light.red",
        S::Green => "light.green",
        S::Blue => "light.blue",
        S::Emission => "light.emission",
        S::Enabled => "light.enabled",
        S::Switchable => "light.switchable",
        S::Gain => "sound.gain",
        S::AudioNear => "sound.near",
        S::AudioFar => "sound.far",
        S::Loop => "sound.loop",
        S::Playing => "sound.playing",
        S::Spatial => "sound.spatial",
        S::Physics => "object.physics",
        S::Pickup => "object.pickup",
        S::NpcOnlyMovement => "object.npc-only",
        S::Mass => "object.mass",
        S::Solid => "object.solid",
        S::StartActive => "object.start-active",
        S::ShadowOnly => "object.shadow-only",
        S::Bidirectional => "object.bidirectional",
        S::EscalatorDirection => "escalator.direction",
        S::EscalatorInitialRunning => "escalator.running",
        S::Locked => "door.locked",
        S::Swing => "door.swing",
        S::Speed => "door.speed",
        S::Once => "trigger.once",
        S::Cooldown => "trigger.cooldown",
        S::Aggregate => "trigger.aggregate",
        S::ExitEvent => "trigger.exit-event",
        S::FogDensity => "fog.density",
        S::FogFalloff => "fog.falloff",
        S::Lifetime => "spawn.lifetime",
        S::SpawnScale => "spawn.scale",
        S::SpawnZone => "spawn.zone",
        S::ZoneCooldown => "spawn.zone-cooldown",
        S::ZoneCount => "spawn.zone-count",
        S::ZoneWidth => "spawn.zone-width",
        S::ZoneDepth => "spawn.zone-depth",
    }
}

const fn sign(command: signs::Command) -> &'static str {
    use signs::Command as C;
    match command {
        C::Add => "sign.add",
        C::Pick => "sign.pick",
        C::Open => "sign.open",
        C::Artwork(_) => "sign.artwork",
        C::Face => "sign.face",
        C::Size(false) => "sign.shrink",
        C::Size(true) => "sign.grow",
        C::Mount => "sign.mount",
    }
}

const fn flicker_key(command: flicker::Command) -> &'static str {
    use flicker::Command as C;
    match command {
        C::Open => "flicker.open",
        C::Tab => "flicker.asset-emission",
        C::GlowPreset(_) => "flicker.asset-preset",
        C::Enabled => "flicker.enabled",
        C::Scope => "flicker.scope",
        C::Auto => "flicker.auto",
        C::Preset => "flicker.preset",
        C::Field(_) => "flicker.field",
        C::Apply => "flicker.apply",
        C::Replace => "flicker.replace",
        C::Edit => "flicker.edit",
        C::Reload => "flicker.reload",
    }
}

const fn lighting_key(command: lighting::Command) -> &'static str {
    use lighting::Command as C;
    match command {
        C::Open => "circuit.open",
        C::Fixture(_) => "circuit.fixture",
        C::AllFixtures => "circuit.all",
        C::Switch(_) => "circuit.switch",
        C::Page(false) => "circuit.previous",
        C::Page(true) => "circuit.next",
        C::Apply => "circuit.apply",
        C::Unlink => "circuit.unlink",
        C::Paint => "circuit.paint",
        C::Preview => "circuit.preview",
        C::NewSwitch => "circuit.add-switch",
    }
}

const fn duct(command: ducts::Command) -> &'static str {
    use ducts::Command as C;
    match command {
        C::Open => "duct.open",
        C::End => "duct.end",
        C::Target(false) => "duct.previous",
        C::Target(true) => "duct.next",
        C::Face(_) => "duct.face",
        C::Snap => "duct.snap",
        C::Apply => "duct.apply",
        C::Edit => "duct.edit",
    }
}

const fn reuse_key(command: reuse::Command) -> &'static str {
    use reuse::Command as C;
    match command {
        C::Open => "reuse.open",
        C::Tab(_) => "reuse.tab",
        C::Field(_) => "reuse.field",
        C::Source => "reuse.source",
        C::SourceBack => "reuse.back",
        C::StyleChoice => "reuse.style-choice",
        C::DetailPreset => "reuse.preset",
        C::Details => "reuse.details",
        C::DetailsApply => "reuse.apply-details",
        C::Linked => "reuse.linked",
        C::Protect => "reuse.protect",
        C::Category(_) => "reuse.category",
        C::Capture => "reuse.capture",
        C::Stamp => "reuse.stamp",
        C::Update => "reuse.update",
        C::Detach => "reuse.detach",
        C::Style => "reuse.style",
        C::Vary => "reuse.vary",
        C::Reset => "reuse.reset",
        C::Rebase => "reuse.rebase",
        C::Apply => "reuse.apply",
        C::Edit => "reuse.edit",
    }
}

const fn author(command: authoring::Command) -> &'static str {
    use authoring::Command as C;
    match command {
        C::Hub => "author.open",
        C::Section(_) => "author.section",
        C::Reset(_) => "author.reset",
        C::PathPoint(true) => "author.add-point",
        C::PathPoint(false) => "author.remove-point",
        C::Open(_) => "author.edit",
        C::Create(_) => "author.create",
        C::EditFields => "author.edit-fields",
        C::Field(_) => "author.field",
        C::Page(false) => "author.previous",
        C::Page(true) => "author.next",
        C::Cycle(_) => "author.cycle",
        C::ToggleWall(_) => "author.toggle-wall",
        C::RibbedGlazing => "author.ribbed-glass",
        C::Frosting => "author.frosting",
        C::RemovePane => "author.remove-pane",
        C::ResetFrosting => "author.reset-frosting",
        C::ReverseWall => "author.reverse-wall",
        C::Record(false) => "author.previous-record",
        C::Record(true) => "author.next-record",
        C::New => "author.new",
        C::Preview => "author.preview",
        C::Apply => "author.apply",
        C::Delete => "author.delete",
        C::Slice => "author.slice",
        C::RouteStep(_) => "author.route-step",
        C::ElevatorStop(false) => "author.previous-stop",
        C::ElevatorStop(true) => "author.next-stop",
        C::EditElevator(_) => "author.elevator",
        C::NativeList(_) => "author.list",
    }
}

const fn elevator(command: elevators::Command) -> &'static str {
    use elevators::Command as C;
    match command {
        C::Place => "elevator.place",
        C::Select(_) => "elevator.select",
        C::Link => "elevator.link",
        C::Level => "elevator.level",
        C::NextLevel => "elevator.next-level",
        C::NextArrival => "elevator.next-arrival",
        C::ApplyLevel => "elevator.apply-level",
        C::Name => "elevator.name",
        C::Advanced => "elevator.advanced",
    }
}

const fn escalator(command: escalators::Command) -> &'static str {
    use escalators::Command as C;
    match command {
        C::Connect => "escalator.connect",
        C::Free => "escalator.free",
        C::Rotate => "escalator.rotate",
        C::Length => "escalator.length",
    }
}

const fn spawn(command: crate::editor::tools::spawns::Command) -> &'static str {
    use crate::editor::tools::spawns::{Command as C, Page};
    match command {
        C::Page(Page::Point) => "spawns.points",
        C::Page(Page::Template) => "spawns.templates",
        C::Page(Page::Group) => "spawns.groups",
        C::Page(Page::Encounter) => "spawns.encounter",
        C::Entry(_) => "spawns.entry",
        C::Field(_) => "spawns.field",
        C::Reset(_) => "spawns.reset",
        C::Choose(_) => "spawns.choose",
        C::Add => "spawns.add",
        C::Duplicate => "spawns.duplicate",
        C::Remove => "spawns.remove",
        C::Prev => "spawns.previous",
        C::Next => "spawns.next",
        C::Back => "spawns.back",
        C::Apply => "spawns.apply",
        C::Accept => "spawns.accept",
    }
}

const fn behavior_key(command: behavior::Command) -> &'static str {
    use behavior::Command as C;
    match command {
        C::Open => "behavior.open",
        C::Agent => "behavior.agent",
        C::Home => "behavior.home",
        C::ResetField(_) => "behavior.reset-field",
        C::Move(false) => "behavior.move-up",
        C::Move(true) => "behavior.move-down",
        C::Setup => "behavior.setup",
        C::Reload => "behavior.reload",
        C::Add(_) => "behavior.add",
        C::Row(_) => "behavior.select",
        C::Remove => "behavior.remove",
        C::Field(_) => "behavior.field",
        C::Choice(_) => "behavior.choose",
        C::Fields(false) => "behavior.previous-fields",
        C::Fields(true) => "behavior.next-fields",
        C::Rows(false) => "behavior.previous-rows",
        C::Rows(true) => "behavior.next-rows",
        C::Apply => "behavior.apply",
        C::Check => "behavior.check",
        C::GenerateCopy => "behavior.copy",
        C::EditSource => "behavior.edit-source",
        C::UseVisual => "behavior.use-visual",
        C::Response(_) => "behavior.response",
        C::Location(_) => "behavior.location",
        C::Locations => "behavior.locations",
        C::Alerts => "behavior.alerts",
        C::Runtime => "behavior.runtime",
        C::RuntimeBack => "behavior.back",
        C::RuntimePage(false) => "behavior.previous-runtime",
        C::RuntimePage(true) => "behavior.next-runtime",
    }
}

const fn cinematic(command: cinematics::Command) -> &'static str {
    use cinematics::Command as C;
    match command {
        C::Open => "cinematic.open",
        C::New => "cinematic.new",
        C::Sequence(_) => "cinematic.sequence",
        C::Row(_) => "cinematic.row",
        C::Add(_) => "cinematic.add",
        C::RemoveRow => "cinematic.remove-row",
        C::Up => "cinematic.up",
        C::Down => "cinematic.down",
        C::Field(_) => "cinematic.field",
        C::CaptureStart => "cinematic.capture-start",
        C::CaptureEnd => "cinematic.capture-end",
        C::Owner => "cinematic.owner",
        C::Destination => "cinematic.destination",
        C::Once => "cinematic.once",
        C::Aim => "cinematic.aim",
        C::Target => "cinematic.target",
        C::AimTarget => "cinematic.aim-target",
        C::Easing => "cinematic.easing",
        C::Script => "cinematic.script",
        C::Handler => "cinematic.handler",
        C::Page(false) => "cinematic.previous",
        C::Page(true) => "cinematic.next",
        C::ListPage(false) => "cinematic.previous-list",
        C::ListPage(true) => "cinematic.next-list",
        C::Apply => "cinematic.apply",
        C::Preview => "cinematic.preview",
        C::Cancel => "cinematic.cancel",
        C::Remove => "cinematic.remove",
    }
}

const fn template(command: templates::Command) -> &'static str {
    use templates::Command as C;
    match command {
        C::Open => "template.open",
        C::Event => "template.event",
        C::Kind => "template.kind",
        C::Actor => "template.actor",
        C::Item => "template.item",
        C::Target => "template.target",
        C::Location => "template.location",
        C::Pick(_) => "template.pick",
        C::Page(false) => "template.previous",
        C::Page(true) => "template.next",
        C::Field(_) => "template.field",
        C::Once => "template.once",
        C::Create => "template.create",
        C::Preview => "template.preview",
        C::Contacts => "template.contacts",
    }
}

const fn logic(command: crate::editor::tools::logic::Command) -> &'static str {
    use crate::editor::tools::logic::Command as C;
    match command {
        C::Open => "logic.open",
        C::Owner(false) => "logic.previous-owner",
        C::Owner(true) => "logic.next-owner",
        C::Binding(false) => "logic.previous-binding",
        C::Binding(true) => "logic.next-binding",
        C::New => "logic.new",
        C::Section(_) => "logic.section",
        C::Add => "logic.add",
        C::Select(_) => "logic.select",
        C::Move(false) => "logic.move-up",
        C::Move(true) => "logic.move-down",
        C::Delete => "logic.delete",
        C::Duplicate => "logic.duplicate",
        C::ChangeKind => "logic.change-kind",
        C::Field(_) => "logic.field",
        C::Clear(_) => "logic.clear",
        C::Choose(_) => "logic.choose",
        C::Page(false) => "logic.previous",
        C::Page(true) => "logic.next",
        C::ApplyInput => "logic.apply-input",
        C::Back => "logic.back",
        C::Commit => "logic.commit",
    }
}
