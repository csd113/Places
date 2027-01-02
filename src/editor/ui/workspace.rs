//! The palette is a keyboard-accessible view of real, visible editor commands.
use super::components::Section;
use super::{ACCENT, Action, ControlId, Hit, INK, MUTED, PANEL, Paint, button, rect, text};
use crate::editor::{
    App, Popup, authoring,
    document::{ObjectId, ObjectKind},
};
use sdl3::{event::Event, keyboard::Keycode, video::Window};

const PER_PAGE: usize = 18;

#[derive(Default)]
pub(in crate::editor) struct Search {
    pub query: String,
    page: usize,
}

type Row = (&'static str, Action, bool);

pub(in crate::editor) fn draw(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let search = &app.dock.commands;
    let commands = results(app);
    let pages = commands.len().div_ceil(PER_PAGE).max(1);
    let page = search.page.min(pages.saturating_sub(1));
    rect(v, [48.0, 28.0, 384.0, 216.0], PANEL);
    text(v, "FIND A COMMAND", 59.0, 37.0, ACCENT, 40);
    text(v, "Cmd/Ctrl K", 168.0, 37.0, MUTED, 20);
    button(
        v,
        hits,
        [363.0, 33.0, 58.0, 13.0],
        "Esc  Close",
        Action::ClosePopup,
        true,
    );
    let prompt = if search.query.is_empty() {
        "Search by tool, task or command name".to_owned()
    } else {
        format!("{}|", search.query)
    };
    button(
        v,
        hits,
        [59.0, 51.0, 362.0, 15.0],
        &prompt,
        Action::CommandSearch,
        true,
    );
    let mut first = true;
    for (index, (label, action, enabled)) in commands
        .iter()
        .skip(page.saturating_mul(PER_PAGE))
        .take(PER_PAGE)
        .enumerate()
    {
        let x = if index < PER_PAGE / 2 { 59.0 } else { 243.0 };
        let y = f32::from(u16::try_from(index % (PER_PAGE / 2)).unwrap_or_default())
            .mul_add(15.0, 74.0);
        let available = *enabled;
        button(v, hits, [x, y, 178.0, 13.0], label, *action, available);
        if first && available {
            if app.focused_action() == Some(Action::CommandSearch) {
                rect(v, [x, y, 1.5, 13.0], ACCENT);
            }
            first = false;
        }
    }
    if commands.is_empty() {
        text(
            v,
            "No commands match. Cmd/Ctrl A clears the search.",
            59.0,
            86.0,
            MUTED,
            77,
        );
    }
    text(
        v,
        "Type to filter   /   Tab to choose   /   Enter to run",
        59.0,
        221.0,
        MUTED,
        63,
    );
    button(
        v,
        hits,
        [318.0, 217.0, 32.0, 14.0],
        "Prev",
        Action::CommandPage(false),
        page > 0,
    );
    text(
        v,
        &format!("{}/{pages}", page.saturating_add(1)),
        355.0,
        221.0,
        INK,
        7,
    );
    button(
        v,
        hits,
        [388.0, 217.0, 33.0, 14.0],
        "Next",
        Action::CommandPage(true),
        page.saturating_add(1) < pages,
    );
}

fn results(app: &App) -> Vec<Row> {
    let query = app.dock.commands.query.to_lowercase();
    let idle = app.compile.is_none() && !app.dialog_open;
    let mut rows = if app.document.is_some() {
        let mut commands = core_commands(app);
        more_commands(app, &mut commands);
        commands
    } else {
        vec![("Project / recover editable sources", Action::Project, idle)]
    };
    rows.extend([
        ("New map", Action::New, idle),
        ("Open map", Action::Open, idle),
        ("Keyboard shortcuts / help", Action::Help, true),
        (
            "Capture editor window",
            Action::Capture,
            app.capture.is_some(),
        ),
    ]);
    if !query.trim().is_empty() {
        rows.retain(|(title, action, _)| {
            let name = title.to_lowercase();
            query
                .split_whitespace()
                .all(|word| name.contains(word) || action.command().contains(word)
                    || matches!(action, Action::Components(page) if page.section == Section::Manage && super::components::manage::matches_row(page.offset,word)))
        });
        rows.sort_by_key(|(title, _, enabled)| {
            (!*enabled, !title.to_lowercase().starts_with(query.trim()))
        });
    }
    rows
}

fn core_commands(app: &App) -> Vec<Row> {
    let editable = app.selected.is_some_and(|id| app.editable(id));
    let prop = editable && matches!(app.selected, Some(ObjectId::Prop(_)));
    let surface = editable
        && app
            .selected
            .is_some_and(crate::editor::Document::supports_surface_material);
    let (context, action, available) = selection_tool(app);
    vec![
        ("Geometry / stairs", Action::Geometry, true),
        ("Props / sounds / signs", Action::Create, true),
        ("Surface material", Action::Materials, surface),
        (
            "Surface grime / reuse",
            Action::Reuse(crate::editor::tools::reuse::Command::Open),
            true,
        ),
        (
            "Light circuits",
            Action::Lighting(crate::editor::tools::lighting::Command::Open),
            true,
        ),
        (
            "Environment / space",
            Action::Author(authoring::Command::Hub),
            true,
        ),
        ("Object settings", Action::Gameplay, editable),
        (context, action, editable && available),
        (
            "Physics and placement",
            Action::Physical(crate::editor::tools::physical::Command::Open),
            prop,
        ),
        (
            "Events and actions",
            Action::Logic(crate::editor::tools::logic::Command::Open),
            true,
        ),
        ("Scripts / Luau", Action::Scripts, true),
        (
            "Cinematics",
            Action::Cinematic(crate::editor::tools::cinematics::Command::Open),
            true,
        ),
        (
            "Game modes / Zombie Horde",
            Action::Components(Section::Modes.first()),
            true,
        ),
        (
            "Prop Hunt / teams and disguises",
            Action::PropHunt(crate::editor::tools::prop_hunt::Command::Open),
            true,
        ),
        ("Navigation inspection", Action::Navigation, true),
        ("Layers / focus / lock", Action::Layers, true),
        ("Safety check", Action::Safety, true),
        (
            "Project / export",
            Action::Project,
            app.compile.is_none() && !app.dialog_open,
        ),
        (
            "Switch level / find a project member",
            Action::ProjectMembers,
            app.compile.is_none() && !app.dialog_open,
        ),
        ("Find scene object", Action::SceneSearch, true),
    ]
}

fn wall_commands(app: &App, rows: &mut Vec<Row>, selected: bool) {
    use crate::editor::tools::construction::Tool;
    rows.extend([
        ("Add room", Action::Add(ObjectKind::Room), true),
        ("Draw wall", Action::Place(Tool::Wall), true),
        (
            "New wall by endpoints / angle",
            Action::Author(authoring::Command::Create(authoring::Tool::WallSegment)),
            true,
        ),
        (
            "Edit wall endpoints / reverse",
            Action::Author(authoring::Command::Open(authoring::Tool::WallSegment)),
            selected
                && matches!(
                    app.selected,
                    Some(ObjectId::Wall(_) | ObjectId::WallSegment(_))
                ),
        ),
        (
            "Cut doorway / opening only",
            Action::Place(Tool::Doorway),
            true,
        ),
        ("Fit working door", Action::Place(Tool::Door), true),
    ]);
}

fn more_commands(app: &App, rows: &mut Vec<Row>) {
    use crate::editor::tools::construction::Tool;
    let selected = app.selected.is_some_and(|id| app.editable(id));
    wall_commands(app, rows, selected);
    rows.extend([
        (
            "Place prop / asset catalog",
            Action::DockTab(super::dock::Tab::Assets),
            true,
        ),
        ("Place ceiling light", Action::Place(Tool::Light), true),
        (
            "Map settings / visual style",
            Action::Components(Section::Map.first()),
            true,
        ),
        (
            "Default finishes / surface material and shine",
            Action::Components(Section::Finishes.first()),
            true,
        ),
        (
            "Player start / spawn position",
            Action::Components(Section::Player.first()),
            true,
        ),
        (
            "Events / script bindings",
            Action::Components(Section::Events.first()),
            selected && Section::Events.supports(app.selected),
        ),
        (
            "Components and capabilities",
            Action::Components(Section::Hub.first()),
            true,
        ),
        (
            "Select rooms for perimeter walls",
            Action::SelectRooms,
            true,
        ),
        (
            "Place elevator",
            Action::Elevator(crate::editor::tools::elevators::Command::Place),
            true,
        ),
        (
            "Connect escalator",
            Action::Escalator(crate::editor::tools::escalators::Command::Connect),
            true,
        ),
        ("Connect floors with stairs", Action::StairWizard, true),
        ("Arches / curved walls", Action::Arches, true),
        ("Railing path", Action::Place(Tool::RailPath), true),
        ("Add sound emitter", Action::Add(ObjectKind::Audio), true),
        ("Add entity", Action::Add(ObjectKind::Entity), true),
        ("Add spawn point", Action::Add(ObjectKind::SpawnPoint), true),
        ("Spawn templates / groups / encounter", Action::Spawns, true),
        ("Pick player start on floor", Action::PlayerPick, true),
        ("Face player in camera direction", Action::PlayerFace, true),
        ("Add trigger volume", Action::Add(ObjectKind::Trigger), true),
        ("Add checkpoint", Action::AddCheckpoint, true),
        (
            "Map health and recovery",
            Action::Components(Section::Health.first()),
            true,
        ),
        (
            "Player tools and weapons",
            Action::Components(Section::Tools.first()),
            true,
        ),
        (
            "Rules / movement speed",
            Action::Components(Section::Movement.first()),
            true,
        ),
        ("Exact transform", Action::Transform, selected),
        (
            "Mount on surface",
            Action::MountSurface,
            selected && matches!(app.selected, Some(ObjectId::Prop(_) | ObjectId::Light(_))),
        ),
        ("Duplicate selection", Action::Duplicate, selected),
        ("Delete selection", Action::Delete, selected),
        ("Frame selection or map", Action::Focus, true),
    ]);
    component_commands(app, rows);
    project_commands(app, rows);
    forms(rows);
}

fn component_commands(app: &App, rows: &mut Vec<Row>) {
    let enabled =
        app.selected.is_some_and(|id| app.editable(id)) && Section::Manage.supports(app.selected);
    rows.extend(
        super::components::manage::groups()
            .map(|(label, page)| (label, Action::Components(page), enabled)),
    );
    rows.push((
        "Typed state / Boolean and text values",
        Action::Components(Section::State.first()),
        enabled && super::components::choices::state_blocked(app).is_none(),
    ));
}

fn project_commands(app: &App, rows: &mut Vec<Row>) {
    let idle = app.compile.is_none() && !app.dialog_open;
    rows.extend([
        ("Check saved levels", Action::CheckSavedLevels, idle),
        ("Save and check project", Action::ProjectCheck, idle),
        ("Test unsaved map", Action::Play, idle),
        ("Play here / camera", Action::PlayCamera, idle),
        ("Play here / pick floor", Action::PlayFloor, idle),
        (
            if app.package_session.is_some() {
                "Update opened package"
            } else {
                "Build selected map"
            },
            Action::Build,
            idle,
        ),
        (
            "Export complete project",
            Action::ProjectField(crate::editor::projects::Field::Export),
            idle && app.package_session.is_none(),
        ),
        ("Open map folder", Action::OpenMapFolder, true),
        (
            if app.package_session.is_some() {
                "Save to opened package"
            } else {
                "Save editable map"
            },
            Action::Save,
            idle,
        ),
        ("Switch Basic / Advanced workspace", Action::Mode, true),
    ]);
}

fn forms(rows: &mut Vec<Row>) {
    use crate::editor::authoring::{Detail, Tool as Form};
    for (label, tool) in [
        ("Water / pools", Form::Water),
        ("Fixture details / light settings", Form::Light),
        ("Sky / ambient light", Form::Sky),
        ("Weather / snow", Form::Weather),
        ("Sun / directional light", Form::Sun),
        ("Ceiling / room sound", Form::Ceiling),
        ("Acoustic materials", Form::AcousticMaterial),
        ("Global floor patch", Form::GlobalPatch),
        ("Global surface region", Form::GlobalRegion),
        ("Room floor detail", Form::LocalFloor),
        ("Elevator links", Form::Elevator),
        ("Shaft", Form::Shaft),
        ("Tunnel", Form::Tunnel),
        ("Window / glass", Form::Glazing),
        ("Window / bare opening", Form::EmptyWindow),
        ("Half wall", Form::Detail(Detail::HalfWall)),
        ("Geometry review area", Form::Detail(Detail::GeometryIntent)),
        ("Timer", Form::Detail(Detail::Timer)),
        ("Void box", Form::Detail(Detail::VoidBox)),
        ("Standalone archway", Form::Detail(Detail::Archway)),
        (
            "Opening shape and dimensions",
            Form::Detail(Detail::Opening),
        ),
        ("Door settings", Form::Detail(Detail::Door)),
        ("Ladder", Form::Detail(Detail::Ladder)),
        ("Threshold", Form::Detail(Detail::Threshold)),
        ("Baseboard", Form::Detail(Detail::Baseboard)),
        ("Surface decal", Form::Detail(Detail::Decal)),
        ("Alternate weather", Form::Detail(Detail::WeatherAlternate)),
        ("Weather cycle", Form::Detail(Detail::WeatherCycle)),
        ("Animated emission", Form::Detail(Detail::Emission)),
        ("Steam effect", Form::Detail(Detail::Effect)),
        ("Fog region", Form::Detail(Detail::FogRegion)),
        ("Ground fog", Form::Detail(Detail::GroundFog)),
        ("Recess", Form::Recess),
        ("Window surround", Form::Surround),
        ("Wall trim", Form::WallTrim),
        ("Curved wall", Form::ArcWall),
        ("Ramp", Form::Ramp),
        ("Deck", Form::Deck),
        ("Pillar", Form::Pillar),
        ("Column", Form::Column),
        ("Actor routes", Form::Route),
        ("Wiring / linked exits", Form::Connection),
        ("Logic nodes", Form::Logic),
        ("Arrival markers", Form::Arrival),
        ("Feltling", Form::Feltling),
        ("Tall Guest", Form::TallGuest),
    ] {
        rows.push((label, Action::Author(authoring::Command::Open(tool)), true));
    }
}

impl App {
    pub(in crate::editor) const fn focus_command_search(&mut self) {
        self.ui_focus = Some(ControlId::popup(Action::CommandSearch));
    }

    pub(in crate::editor) fn command_page(&mut self, forward: bool) {
        let pages = results(self).len().div_ceil(PER_PAGE);
        let state = &mut self.dock.commands;
        state.page = if forward {
            state.page.saturating_add(1).min(pages.saturating_sub(1))
        } else {
            state.page.saturating_sub(1)
        };
        self.focus_command_search();
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "The command palette owns search text and result navigation. Tab and pointer activation use normal focus routing."
    )]
    pub(in crate::editor) fn command_search_event(
        &mut self,
        event: &Event,
        window: &Window,
        hits: &[Hit],
    ) -> bool {
        if !matches!(self.popup, Some(Popup::Workspace)) {
            return false;
        }
        match event {
            Event::TextInput { text, .. } => {
                if !text.chars().any(char::is_control)
                    && self.dock.commands.query.len().saturating_add(text.len()) <= 256
                {
                    self.dock.commands.query.push_str(text);
                }
            }
            Event::MouseWheel { y, direction, .. } if *y != 0.0 => {
                let flipped = *direction == sdl3::mouse::MouseWheelDirection::Flipped;
                self.command_page((*y < 0.0) != flipped);
                return true;
            }
            Event::KeyDown {
                keycode: Some(key),
                keymod,
                repeat,
                ..
            } => match key {
                Keycode::Escape | Keycode::Tab => return false,
                Keycode::K | Keycode::A if crate::editor::input::command(*keymod) => {
                    self.dock.commands.query.clear();
                }
                Keycode::Backspace => {
                    let _last = self.dock.commands.query.pop();
                }
                Keycode::PageUp | Keycode::PageDown => {
                    self.command_page(*key == Keycode::PageDown);
                    return true;
                }
                Keycode::Return if !repeat => {
                    if self.focused_action() != Some(Action::CommandSearch) {
                        return false;
                    }
                    if let Some(hit) = hits.iter().find(|hit| {
                        hit.enabled
                            && !matches!(
                                hit.action,
                                Action::CommandSearch | Action::ClosePopup | Action::CommandPage(_)
                            )
                    }) {
                        self.activate_hit(hit, window);
                    }
                    return true;
                }
                _ => return true,
            },
            _ => return false,
        }
        self.dock.commands.page = 0;
        self.focus_command_search();
        true
    }
}
fn selection_tool(app: &App) -> (&'static str, Action, bool) {
    let selected = app.selected.is_some();
    match app.selected {
        Some(ObjectId::Light(_)) => (
            "Light flicker >",
            Action::Flicker(crate::editor::tools::flicker::Command::Open),
            true,
        ),
        Some(ObjectId::Prop(index))
            if app
                .document
                .as_ref()
                .and_then(|d| d.level().props.get(index))
                .is_some_and(|p| crate::editor::tools::ducts::supported(&p.model)) =>
        {
            (
                "Duct joins >",
                Action::Duct(crate::editor::tools::ducts::Command::Open),
                true,
            )
        }
        Some(ObjectId::Prop(_)) => (
            "NPC behavior >",
            Action::Behavior(crate::editor::tools::behavior::Command::Open),
            true,
        ),
        Some(ObjectId::Decal(_)) => (
            "Wall sign / decal >",
            Action::Sign(crate::editor::tools::signs::Command::Open),
            true,
        ),
        Some(ObjectId::WallSegment(_)) => (
            "Wall endpoints >",
            Action::Author(authoring::Command::Open(authoring::Tool::WallSegment)),
            selected,
        ),
        Some(ObjectId::Wall(_)) => (
            "Wall dimensions >",
            Action::Author(authoring::Command::Open(authoring::Tool::Wall)),
            true,
        ),
        Some(ObjectId::Room(_)) => ("Room shape >", Action::Shape, true),
        Some(
            ObjectId::Column(_)
            | ObjectId::Pillar(_)
            | ObjectId::ArcWall(_)
            | ObjectId::Ramp(_)
            | ObjectId::FloorRegion(_)
            | ObjectId::Audio(_)
            | ObjectId::SpawnPoint(_)
            | ObjectId::Door(_)
            | ObjectId::Trigger(_)
            | ObjectId::FogRegion(_)
            | ObjectId::GroundFog(_),
        )
        | None => (
            "Actions and conditions >",
            Action::GameplayActions,
            selected,
        ),
    }
}
