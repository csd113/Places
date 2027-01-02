//! One reversible prop edit, including its source-local lights and rigid shape.

mod appearance;
mod controls;
mod fields;
mod mechanism;
mod profile;
mod shape;
mod targets;
mod view;

use sdl3::event::Event;
use sdl3::keyboard::{Keycode, Mod};

use crate::editor::App;
use crate::editor::actions::Popup;
use crate::editor::document::physics_placement::Properties;
use crate::editor::document::{Document, EditRevision, ObjectHandle, ObjectId};
use crate::editor::ui::{Action, Hit, Paint};
use crate::engine::assets::AssetCatalog;
use crate::engine::level::LightShapeKind;
use crate::engine::physics::{BodyMotion, PhysicsDef};

pub(in crate::editor) use fields::{Axis, Field};
pub(in crate::editor) use mechanism::Mechanism;
pub(in crate::editor) use shape::Shape;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Page {
    Body,
    Contacts,
    Collider,
    Part,
    Water,
    Model,
    Materials,
    Lights,
    Source,
    Mechanism,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Flag {
    Pickup,
    NpcOnly,
    Solid,
    Size,
    Drag,
    Float,
    Span,
    Occludes,
    Emission,
    LightPower,
    Caustics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum List {
    Part,
    Point,
    Slot,
    Material,
    Texture,
    Light,
    Group,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Command {
    Open,
    Page(Page),
    Mechanism(Mechanism),
    Motion(Option<BodyMotion>),
    Shape(Shape),
    Primitive(Shape),
    Toggle(Flag),
    Input(Field),
    Browse,
    Choose(usize),
    Back,
    Next(List),
    Previous(List),
    Add(List),
    Remove(List),
    LightShape(LightShapeKind),
    Falloff,
    ColorDefault,
    Projection,
    Check,
    Apply,
}

impl Command {
    pub(in crate::editor) const fn id(self) -> &'static str {
        match self {
            Self::Open => "physical.open",
            Self::Page(_) => "physical.page",
            Self::Mechanism(command) => command.key(),
            Self::Motion(_) => "physical.motion",
            Self::Shape(_) => "physical.shape",
            Self::Primitive(_) => "physical.part-shape",
            Self::Toggle(_) => "physical.toggle",
            Self::Input(_) => "physical.field",
            Self::Browse => "physical.browse",
            Self::Choose(_) => "physical.choose",
            Self::Back => "physical.back",
            Self::Next(_) => "physical.next",
            Self::Previous(_) => "physical.previous",
            Self::Add(_) => "physical.add",
            Self::Remove(_) => "physical.remove",
            Self::LightShape(_) => "physical.light-shape",
            Self::Falloff => "physical.falloff",
            Self::ColorDefault => "physical.default-color",
            Self::Projection => "physical.projection",
            Self::Check => "physical.check",
            Self::Apply => "physical.apply",
        }
    }
}

struct Input {
    field: Field,
    text: String,
    replace: bool,
}

pub(in crate::editor) struct Draft {
    index: usize,
    revision: EditRevision,
    handle: ObjectHandle,
    properties: Properties,
    model: profile::Model,
    suspended: Option<PhysicsDef>,
    page: Page,
    active: Option<Input>,
    picker: Option<appearance::Picker>,
    error: Option<String>,
    checked: bool,
    part: usize,
    point: usize,
    slot: u16,
    light: usize,
    side_view: bool,
    contact_index: usize,
    panel_circuit: Option<(String, bool)>,
}

impl Draft {
    fn new(app: &App) -> Result<Self, String> {
        let document = app.document.as_ref().ok_or("Open a project first")?;
        let Some(id @ ObjectId::Prop(index)) = app.selected else {
            return Err("Select a prop to edit its model, lights or body".into());
        };
        if !app.editable(id) {
            return Err("Unlock the selected prop before editing its properties".into());
        }
        let prop = document
            .level()
            .props
            .get(index)
            .ok_or("The selected prop no longer exists")?;
        let properties = document.prop_properties(index)?;
        let slot = properties
            .material_overrides
            .keys()
            .chain(properties.emission_overrides.keys())
            .copied()
            .min()
            .unwrap_or_default();
        Ok(Self {
            index,
            revision: document.revision(),
            handle: document
                .handle(id)
                .ok_or("The selected prop no longer exists")?,
            properties,
            model: profile::Model::load(app, prop),
            suspended: None,
            page: Page::Body,
            active: None,
            picker: None,
            error: None,
            checked: false,
            part: 0,
            point: 0,
            slot,
            light: 0,
            side_view: false,
            contact_index: 0,
            panel_circuit: prop.light_switch.as_ref().map(|group| {
                let powered = document
                    .level()
                    .ceiling_lights
                    .iter()
                    .any(|light| light.switch_group.as_ref() == Some(group) && light.enabled);
                (group.clone(), powered)
            }),
        })
    }

    pub(in crate::editor) const fn wants_text(&self) -> bool {
        self.active.is_some()
    }

    pub(in crate::editor) fn diagnostic(&self) -> Option<(&str, Option<Command>)> {
        let command = self
            .active
            .as_ref()
            .map(|input| Command::Input(input.field));
        Some((self.error.as_deref()?, command))
    }

    fn accept_input(&mut self, catalog: &AssetCatalog) -> Result<(), String> {
        if let Some(input) = self.active.take() {
            if !input.replace
                && let Err(error) = self.set(input.field, input.text.trim(), catalog)
            {
                self.active = Some(input);
                return Err(error);
            }
            self.error = None;
        }
        Ok(())
    }

    fn execute(
        &mut self,
        command: Command,
        catalog: &AssetCatalog,
        document: &mut Document,
        browser: &mut crate::editor::browser::Browser,
    ) -> Result<(), String> {
        if document.revision() != self.revision
            || document.handle(ObjectId::Prop(self.index)) != Some(self.handle)
        {
            return Err("The scene changed. Reopen the prop to edit the current revision.".into());
        }
        // A picker can repair an invalid typed ID. Back restores that exact
        // unfinished input, while choosing or restoring replaces it.
        let asset_input = self
            .active
            .as_ref()
            .is_some_and(|input| matches!(input.field, Field::Material | Field::Texture));
        if asset_input && matches!(command, Command::Remove(List::Texture | List::Material)) {
            self.active = None;
        } else if !asset_input || command != Command::Browse {
            self.accept_input(catalog)?;
        }
        self.checked = false;
        self.error = None;
        match command {
            Command::Page(page) => self.page = page,
            Command::Browse => self.browse(browser)?,
            Command::Choose(index) => self.choose(index, catalog, browser)?,
            Command::Back => self.back_to_properties(),
            Command::Mechanism(action) => self.mechanism(action)?,
            Command::Motion(motion) => self.motion(motion, document)?,
            Command::Shape(shape) => self.set_shape(shape)?,
            Command::Primitive(shape) => self.set_primitive(shape)?,
            Command::Toggle(flag) => self.toggle(flag)?,
            Command::Input(field) => {
                self.active = Some(Input {
                    field,
                    text: self.value(field)?,
                    replace: true,
                });
            }
            Command::Next(list) | Command::Previous(list) => {
                self.step(
                    list,
                    matches!(command, Command::Next(_)),
                    catalog,
                    browser,
                    document,
                )?;
            }
            Command::Add(list) => self.add(list, document)?,
            Command::Remove(list) => self.remove(list)?,
            Command::LightShape(shape) => self.change_light_shape(shape)?,
            Command::Falloff => self.cycle_falloff()?,
            Command::ColorDefault => self.light_mut()?.color = None,
            Command::Projection => self.side_view = !self.side_view,
            Command::Check | Command::Apply => {
                self.check_appearance(catalog)?;
                let edit = document.prepare_prop_properties(self.index, &self.properties)?;
                let prop = edit
                    .level()
                    .props
                    .get(self.index)
                    .ok_or("The prop no longer exists")?;
                self.model.check_physics(catalog, prop)?;
                if command == Command::Apply {
                    document.commit_candidate(edit)?;
                } else {
                    crate::engine::loader::validate_live_level_assets(edit.level())?;
                    self.checked = true;
                }
            }
            Command::Open => return Err("The prop is already open".into()),
        }
        Ok(())
    }
}

impl App {
    pub(in crate::editor) fn physical_action(&mut self, action: Action) -> Result<bool, String> {
        let Action::Physical(command) = action else {
            return Ok(false);
        };
        if matches!(
            command,
            Command::Open | Command::Mechanism(Mechanism::Inspect)
        ) {
            let mut draft = Draft::new(self)?;
            if command == Command::Mechanism(Mechanism::Inspect) {
                if !draft.mechanism_available() {
                    return Err("Select an animated door or electrical panel.".into());
                }
                draft.page = Page::Mechanism;
            }
            self.popup = Some(Popup::Physical(Box::new(draft)));
            return Ok(true);
        }
        let Some(Popup::Physical(draft)) = &mut self.popup else {
            return Err("Open a prop's properties first".into());
        };
        let document = self.document.as_mut().ok_or("Open a project first")?;
        if let Err(error) = draft.execute(command, &self.catalog, document, &mut self.browser) {
            if let Some(input) = &draft.active {
                let field = Action::Physical(Command::Input(input.field));
                self.ui_focus = Some(crate::editor::ui::ControlId::popup(field));
            }
            draft.error = Some(error);
        } else if command == Command::Browse {
            self.ui_focus = Some(crate::editor::ui::ControlId::popup(Action::BrowserSearch));
            self.dock.search = true;
        } else if matches!(command, Command::Back | Command::Choose(_)) {
            self.dock.search = false;
            self.ui_focus = Some(draft.appearance_focus());
        } else if command == Command::Check {
            self.status = "Prop settings checked. Apply to update the map.".into();
        } else if command == Command::Apply {
            let changed = draft.revision != document.revision();
            self.popup = None;
            if changed {
                self.changed();
                self.status = "Prop settings applied.".into();
            } else {
                self.status = "Prop settings are unchanged.".into();
            }
        }
        Ok(true)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Prop fields consume text edits only. The shared modal handles navigation, escape and pointer events."
    )]
    pub(in crate::editor) fn physical_event(&mut self, event: &Event) -> bool {
        let Some(Popup::Physical(draft)) = &mut self.popup else {
            return false;
        };
        if draft.picker.is_some()
            && matches!(
                event,
                Event::KeyDown {
                    keycode: Some(Keycode::Escape),
                    keymod: _,
                    timestamp: _,
                    window_id: _,
                    scancode: _,
                    repeat: false,
                    which: _,
                    raw: _,
                }
            )
        {
            draft.back_to_properties();
            self.ui_focus = Some(draft.appearance_focus());
            draft.error = None;
            self.dock.search = false;
            return true;
        }
        let Some(input) = &mut draft.active else {
            return false;
        };
        match event {
            Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } => {
                let retained = if input.replace { 0 } else { input.text.len() };
                if retained.saturating_add(text.len()) > 512 {
                    draft.error = Some("This field accepts up to 512 bytes".into());
                    return true;
                }
                if input.replace {
                    input.text.clear();
                    input.replace = false;
                }
                input.text.push_str(text);
            }
            Event::KeyDown {
                keycode: Some(key),
                keymod,
                timestamp: _,
                window_id: _,
                scancode: _,
                repeat: _,
                which: _,
                raw: _,
            } => match key {
                Keycode::A
                    if keymod.intersects(
                        Mod::LCTRLMOD | Mod::RCTRLMOD | Mod::LGUIMOD | Mod::RGUIMOD,
                    ) =>
                {
                    input.replace = true;
                }
                Keycode::Backspace | Keycode::Delete => {
                    if input.replace {
                        input.text.clear();
                        input.replace = false;
                    } else {
                        let _removed = input.text.pop();
                    }
                }
                Keycode::Return | Keycode::KpEnter | Keycode::Tab => {
                    if let Err(error) = draft.accept_input(&self.catalog) {
                        draft.error = Some(error);
                        return true;
                    }
                    return *key != Keycode::Tab;
                }
                Keycode::Escape => return false,
                _ => return true,
            },
            _ => return false,
        }
        draft.error = None;
        true
    }
}

pub(in crate::editor) fn draw(app: &App, draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    view::draw(app, draft, v, hits);
}
