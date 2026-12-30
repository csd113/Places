//! Bounded scene-name filtering keeps large authored scenes easy to select.

use std::cell::RefCell;
use std::collections::BTreeMap;

use sdl3::event::Event;
use sdl3::keyboard::{Keycode, Mod};

use super::{
    App,
    actions::Popup,
    document::{Document, EditRevision, ObjectId},
};

pub(super) const ROOM_PAGE_SIZE: usize = 8;
const SCENE_PAGE_SIZE: usize = 14;

#[derive(Default)]
pub(super) struct SceneIndex {
    data: RefCell<Index>,
}

#[derive(Default)]
struct Index {
    revision: Option<EditRevision>,
    slots: BTreeMap<ObjectId, usize>,
    labels: Vec<String>,
    filter: Option<Filter>,
    visible: Vec<usize>,
}

#[derive(PartialEq, Eq)]
struct Filter {
    query: String,
    hidden: [bool; 4],
    isolated: Option<ObjectId>,
}

impl SceneIndex {
    fn current(&self, doc: &Document) -> std::cell::RefMut<'_, Index> {
        let mut data = self.data.borrow_mut();
        if data.revision != Some(doc.revision()) {
            data.revision = Some(doc.revision());
            data.filter = None;
            data.slots.clear();
            data.labels.clear();
            for (slot, object) in doc.objects().iter().enumerate() {
                let _old = data.slots.insert(object.id, slot);
                let (group, _) = object.id.collection();
                data.labels
                    .push(format!("{group} {}", object.label).to_lowercase());
            }
        }
        data
    }

    fn search(&self, app: &App, value: &str) -> std::cell::Ref<'_, [usize]> {
        if let Some(doc) = &app.document {
            let mut data = self.current(doc);
            let filter = Filter {
                query: value.to_lowercase(),
                hidden: app.focus.hidden,
                isolated: app.focus.isolated,
            };
            if data.filter.as_ref() != Some(&filter) {
                let Index {
                    labels,
                    visible,
                    revision: _,
                    slots: _,
                    filter: _,
                } = &mut *data;
                visible.clear();
                for (slot, (object, label)) in doc.objects().iter().zip(labels).enumerate() {
                    if filter
                        .query
                        .split_whitespace()
                        .all(|part| label.contains(part))
                        && app.focus.included(doc.level(), object.id)
                    {
                        visible.push(slot);
                    }
                }
                data.filter = Some(filter);
            }
        } else {
            self.data.borrow_mut().visible.clear();
        }
        std::cell::Ref::map(self.data.borrow(), |data| data.visible.as_slice())
    }
}

pub(super) fn draw_search(
    app: &App,
    v: &mut super::ui::Paint<'_>,
    hits: &mut Vec<super::ui::Hit>,
    value: &str,
) {
    use super::ui::{self, Action};
    ui::rect(v, [52.0, 42.0, 376.0, 200.0], [0.105, 0.14, 0.185, 1.0]);
    ui::text(v, "SCENE / FIND OBJECTS", 62.0, 51.0, ui::INK, 70);
    ui::button(
        v,
        hits,
        [62.0, 64.0, 350.0, 12.0],
        &format!("Search: {value}|"),
        Action::SceneSearch,
        true,
    );
    let objects = app.dock.scene.search(app, value);
    for (offset, object) in objects
        .iter()
        .skip(app.object_scroll)
        .take(SCENE_PAGE_SIZE)
        .filter_map(|&slot| app.document.as_ref()?.objects().get(slot))
        .enumerate()
    {
        let column = u16::try_from(offset / 7).unwrap_or(0);
        let row = u16::try_from(offset % 7).unwrap_or(0);
        ui::button(
            v,
            hits,
            [
                f32::from(column).mul_add(181.0, 62.0),
                f32::from(row).mul_add(17.0, 83.0),
                176.0,
                14.0,
            ],
            &format!(
                "{}{}",
                if app.editable(object.id) { "" } else { "[L] " },
                object.label
            ),
            Action::Select(object.id),
            true,
        );
    }
    if objects.is_empty() {
        ui::text(v, "No matching objects", 62.0, 95.0, ui::MUTED, 60);
    }
    ui::button(
        v,
        hits,
        [62.0, 211.0, 62.0, 12.0],
        "< Previous",
        Action::ScenePage(false),
        app.object_scroll > 0,
    );
    ui::button(
        v,
        hits,
        [128.0, 211.0, 62.0, 12.0],
        "Next >",
        Action::ScenePage(true),
        app.object_scroll.saturating_add(SCENE_PAGE_SIZE) < objects.len(),
    );
    ui::button(
        v,
        hits,
        [357.0, 223.0, 61.0, 12.0],
        "Close",
        Action::ClosePopup,
        true,
    );
    ui::text(
        v,
        "Type to filter / Ctrl-Cmd A clears / Esc closes",
        62.0,
        227.0,
        ui::MUTED,
        72,
    );
}

impl App {
    pub(super) fn update_room_selection(&mut self, action: super::ui::Action) {
        use super::ui::Action;
        if self.viewport.selected_rooms.is_some()
            && !matches!(
                action,
                Action::SelectRooms
                    | Action::PerimeterWalls
                    | Action::RoomPage(_)
                    | Action::Select(ObjectId::Room(_))
                    | Action::Focus
                    | Action::Grid
                    | Action::Mode
                    | Action::Workspace
                    | Action::CommandSearch
                    | Action::CommandPage(_)
                    | Action::Save
                    | Action::SceneSearch
                    | Action::ScenePage(_)
                    | Action::ClosePopup
            )
        {
            self.viewport.selected_rooms = None;
        }
    }

    fn room_available(&self, index: usize) -> bool {
        let id = ObjectId::Room(index);
        self.editable(id)
            && self.document.as_ref().is_some_and(|doc| {
                doc.level().rooms.get(index).is_some() && self.focus.included(doc.level(), id)
            })
    }

    pub(super) fn toggle_room(&mut self, index: usize) -> Result<(), String> {
        if !self.room_available(index) {
            return Err("Select a visible, unlocked floor room.".into());
        }
        let rooms = self
            .viewport
            .selected_rooms
            .as_mut()
            .ok_or("Choose Select rooms first.")?;
        if !rooms.remove(&index) {
            let _new = rooms.insert(index);
        }
        self.dock.room_page = index / ROOM_PAGE_SIZE;
        self.status = format!(
            "{} selected. Click a floor or room row to toggle it.",
            rooms.len()
        );
        Ok(())
    }

    fn select_rooms(&mut self) -> Result<(), String> {
        if self.viewport.selected_rooms.take().is_some() {
            self.status = "Room selection cleared.".into();
            return Ok(());
        }
        if self.document.is_none() {
            return Err("Open a map first.".into());
        }
        let seed = self.selected.take();
        self.navigation.visible = false;
        self.lighting.painting = false;
        self.viewport.select(None);
        self.viewport.highlight(None, &[]);
        self.viewport.selected_rooms = Some(std::collections::BTreeSet::new());
        self.dock.room_page = 0;
        self.status = "Click floors or room rows to select them. Esc clears the selection.".into();
        if let Some(ObjectId::Room(index)) = seed
            && self.room_available(index)
        {
            self.toggle_room(index)?;
        }
        Ok(())
    }

    fn perimeter_walls(&mut self) -> Result<(), String> {
        let single;
        let rooms = if let Some(rooms) = &self.viewport.selected_rooms {
            rooms
        } else if let Some(ObjectId::Room(index)) = self.selected {
            single = std::collections::BTreeSet::from([index]);
            &single
        } else {
            return Err("Select one or more floor rooms first.".into());
        };
        if rooms.is_empty() || !rooms.iter().all(|&index| self.room_available(index)) {
            return Err("Choose visible, unlocked floor rooms.".into());
        }
        let count = self
            .document
            .as_mut()
            .ok_or("Open a map first.")?
            .add_perimeter_walls(rooms)?;
        if count == 0 {
            self.status = "No missing walls. Existing openings and gaps kept.".into();
        } else {
            // A wall append keeps every room index intact. All other scene
            // changes dismiss the group through the usual selection reset.
            let group = self.viewport.selected_rooms.take();
            self.changed();
            self.viewport.selected_rooms = group;
            self.status = format!("Added {count} perimeter walls. Undo removes the whole set.");
        }
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only selection and field-sheet actions belong to this contextual handler."
    )]
    pub(super) fn selection_ui_action(
        &mut self,
        action: super::ui::Action,
    ) -> Result<bool, String> {
        use super::ui::Action;
        match action {
            Action::SelectRooms => self.select_rooms()?,
            Action::PerimeterWalls => self.perimeter_walls()?,
            Action::RoomPage(next) => {
                self.dock.room_page = if next {
                    self.dock.room_page.saturating_add(1)
                } else {
                    self.dock.room_page.saturating_sub(1)
                };
            }
            Action::SceneSearch => {
                if !matches!(self.popup, Some(Popup::SceneSearch(_))) {
                    self.object_scroll = 0;
                    self.popup = Some(Popup::SceneSearch(self.object_query.clone()));
                }
            }
            Action::ScenePage(forward) => {
                self.object_scroll = if forward {
                    self.object_scroll.saturating_add(SCENE_PAGE_SIZE)
                } else {
                    self.object_scroll.saturating_sub(SCENE_PAGE_SIZE)
                };
            }
            Action::PreviewSound(index) => self.preview_sound(index)?,
            Action::StopPreviewSound => {
                self.preview_audio.clear_world();
                self.sound_preview_until = None;
            }
            Action::Select(ObjectId::Room(index)) if self.viewport.selected_rooms.is_some() => {
                self.toggle_room(index)?;
                self.popup = None;
            }
            Action::Select(id) => {
                self.selected = Some(id);
                if let Some(Popup::SceneSearch(value)) = &self.popup {
                    self.object_query.clone_from(value);
                    self.popup = None;
                }
                self.viewport.select(Some(id));
                self.viewport.highlight(None, &[]);
            }
            Action::Field(field) => self.open_number(field)?,
            Action::Assets | Action::Materials | Action::WallSideMaterials(_) => {
                let wall_side = if let Action::WallSideMaterials(side) = action {
                    let Some(id @ (ObjectId::Wall(_) | ObjectId::WallSegment(_))) = self.selected
                    else {
                        return Err("Select a wall first".into());
                    };
                    Some((id, side))
                } else {
                    None
                };
                self.browser.room_surface = super::browser::RoomSurface::Surface;
                self.browser.reset_picker();
                self.popup = Some(Popup::Library {
                    materials: action != Action::Assets,
                    page: 0,
                    wall_side,
                });
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn selected_label(&self) -> Option<&str> {
        let (document, id) = self.document.as_ref().zip(self.selected)?;
        let slot = *self.dock.scene.current(document).slots.get(&id)?;
        Some(document.objects().get(slot)?.label.as_str())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "The scene filter only consumes its own text and keyboard events."
    )]
    pub(super) fn search_event(&mut self, event: &Event) -> bool {
        let field_focused = self.focused_action() == Some(super::ui::Action::SceneSearch);
        if let Some(Popup::SceneSearch(query)) = &self.popup
            && let Event::MouseWheel {
                y,
                timestamp: _,
                window_id: _,
                which: _,
                x: _,
                direction,
                mouse_x: _,
                mouse_y: _,
                integer_x: _,
                integer_y: _,
            } = event
        {
            let forward = (*y < 0.0) != (*direction == sdl3::mouse::MouseWheelDirection::Flipped);
            let count = self.dock.scene.search(self, query).len();
            if *y != 0.0 {
                if forward && self.object_scroll.saturating_add(SCENE_PAGE_SIZE) < count {
                    self.object_scroll = self.object_scroll.saturating_add(SCENE_PAGE_SIZE);
                } else if !forward {
                    self.object_scroll = self.object_scroll.saturating_sub(SCENE_PAGE_SIZE);
                }
            }
            return true;
        }
        let Some(Popup::SceneSearch(value)) = &mut self.popup else {
            return false;
        };
        match event {
            Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } => {
                if !field_focused {
                    return false;
                }
                if value.len().saturating_add(text.len()) <= 64 {
                    value.push_str(text);
                    self.object_scroll = 0;
                }
            }
            Event::KeyDown {
                keycode: Some(key),
                keymod: _,
                timestamp: _,
                window_id: _,
                scancode: _,
                repeat: _,
                which: _,
                raw: _,
            } if *key == Keycode::Tab || (!field_focused && *key != Keycode::Escape) => {
                return false;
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
            } => match *key {
                Keycode::A
                    if keymod.intersects(
                        Mod::LCTRLMOD | Mod::RCTRLMOD | Mod::LGUIMOD | Mod::RGUIMOD,
                    ) =>
                {
                    value.clear();
                    self.object_scroll = 0;
                }
                Keycode::Backspace => {
                    let _removed = value.pop();
                    self.object_scroll = 0;
                }
                Keycode::Return => {
                    self.object_query.clone_from(value);
                    self.object_scroll = 0;
                }
                Keycode::Escape => self.popup = None,
                _ => {}
            },
            Event::MouseButtonUp {
                timestamp: _,
                window_id: _,
                which: _,
                mouse_btn: _,
                clicks: _,
                x: _,
                y: _,
            } => return false,
            _ => {}
        }
        true
    }
}
