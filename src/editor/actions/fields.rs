//! Numeric entry and validation for the selected object or geometry tool.

use crate::editor::{App, actions::Popup, document, input::command, ui::Action};
use crate::engine::level::{OpeningShape, WallAxis, WallDef};
use document::{
    ObjectId,
    wall_edit::{DoorwayPlacement, DoorwayTarget},
};
use sdl3::{event::Event, keyboard::Keycode};

impl App {
    pub(super) fn nudge(&mut self, field: usize, positive: bool) -> Result<(), String> {
        let value = self.field(field)?;
        let amount = if matches!(field, 6 | 11 | 12) {
            if matches!(self.selected, Some(ObjectId::Prop(_))) {
                15.0
            } else {
                90.0
            }
        } else {
            self.step
        };
        self.apply_field(field, value + if positive { amount } else { -amount })?;

        Ok(())
    }

    pub(in crate::editor) fn open_number(&mut self, field: usize) -> Result<(), String> {
        let value = self.field(field)?;
        self.popup = Some(Popup::number(field, value.to_string()));
        Ok(())
    }

    pub(in crate::editor) fn field_label(&self, field: usize) -> &'static str {
        if let Some(edge) = document::room_resize::Edge::from_field(field) {
            return edge.prompt();
        }
        if let Some((_, label, placement)) = opening_control(field) {
            let Ok(axis) = self.selected_wall().map(WallDef::axis) else {
                return label;
            };
            return match (placement, axis) {
                (DoorwayPlacement::Arched(OpeningShape::FloorArch), WallAxis::X) => {
                    "Floor arch at world X (m)"
                }
                (DoorwayPlacement::Arched(OpeningShape::FloorArch), WallAxis::Z) => {
                    "Floor arch at world Z (m)"
                }
                (DoorwayPlacement::Arched(_), WallAxis::X) => "Arch at world X (m)",
                (DoorwayPlacement::Arched(_), WallAxis::Z) => "Arch at world Z (m)",
                (DoorwayPlacement::Rectangular, WallAxis::X) => "Doorway at world X (m)",
                (DoorwayPlacement::Rectangular, WallAxis::Z) => "Doorway at world Z (m)",
                (DoorwayPlacement::WithLeaf | DoorwayPlacement::StyledLeaf(_), WallAxis::X) => {
                    "Door at world X (m)"
                }
                (DoorwayPlacement::WithLeaf | DoorwayPlacement::StyledLeaf(_), WallAxis::Z) => {
                    "Door at world Z (m)"
                }
            };
        }
        match field {
            crate::editor::tools::escalators::LENGTH_FIELD => {
                "Escalator length including plates (m)"
            }
            document::wall_edit::SPLIT_FIELD => "Wall split world coordinate (m)",
            CHIMNEY_HEIGHT_FIELD => "Chimney top above hood underside (local m)",
            11 => "Pitch (degrees)",
            12 => "Roll (degrees)",
            100.. => crate::editor::actions::gameplay::number_setting(field)
                .map_or("Gameplay property", |(_, name)| name),
            7 => "Opening X (m)",
            8 => "Opening Z (m)",
            9 => "Opening width (m)",
            10 => "Opening depth (m)",
            0 if matches!(self.selected, Some(ObjectId::Room(_))) => "West X (m)",
            0 => "X (m)",
            1 if matches!(self.selected, Some(ObjectId::Room(_))) => "Floor elevation (m)",
            1 if matches!(self.selected, Some(ObjectId::Prop(_))) => "Y relative to room floor (m)",
            1 if matches!(
                self.selected,
                Some(document::ObjectId::Ramp(_) | document::ObjectId::FloorRegion(_))
            ) =>
            {
                "Offset from room base (m)"
            }
            1 => "Y (m)",
            2 if matches!(self.selected, Some(ObjectId::Room(_))) => "North Z (m)",
            2 => "Z (m)",
            3 if matches!(self.selected, Some(ObjectId::Room(_))) => "Width from west edge (m)",
            3 if matches!(self.selected, Some(ObjectId::Prop(_))) => "Uniform scale",
            3 if matches!(self.selected, Some(ObjectId::Pillar(_))) => "Diameter (m)",
            3 if matches!(self.selected, Some(ObjectId::WallSegment(_))) => "Length (m)",
            3 => "Width (m)",
            4 if matches!(self.selected, Some(document::ObjectId::Ramp(_))) => {
                "Signed ramp rise (m)"
            }
            4 if matches!(self.selected, Some(ObjectId::Room(_))) => "Room height to eaves (m)",
            4 => "Height (m)",
            5 if matches!(self.selected, Some(ObjectId::Room(_))) => "Depth from north edge (m)",
            5 if matches!(self.selected, Some(ObjectId::Door(_))) => "Door thickness (m)",
            5 if matches!(self.selected, Some(ObjectId::WallSegment(_))) => "Wall thickness (m)",
            5 => "Depth (m)",
            6 if matches!(self.selected, Some(ObjectId::Decal(_))) => "In-plane spin (degrees)",
            6 if matches!(self.selected, Some(ObjectId::Ramp(_))) => "Turn (degrees)",
            6 if matches!(self.selected, Some(ObjectId::WallSegment(_))) => "Heading (degrees)",
            6 => "Yaw (degrees)",
            _ => "Transform value",
        }
    }

    pub(in crate::editor) fn field(&self, field: usize) -> Result<f32, String> {
        if field == CHIMNEY_HEIGHT_FIELD {
            let (_, duct) = self.selected_hood()?;
            return Ok(duct.height());
        }
        if field == document::wall_edit::SPLIT_FIELD || opening_control(field).is_some() {
            let wall = self.selected_wall()?;
            return Ok(wall.length().mul_add(0.5, wall_origin(wall)));
        }
        if document::room_resize::Edge::from_field(field).is_some() {
            return Ok(0.0);
        }
        if field >= 100 {
            return self.gameplay_number(field);
        }
        if (7..=10).contains(&field) {
            return self
                .opening_rect
                .as_ref()
                .and_then(|rect| rect.get(field.saturating_sub(7)))
                .copied()
                .ok_or_else(|| "Open room shape tools first".into());
        }
        let transform = self
            .document
            .as_ref()
            .ok_or("Open a project first")?
            .transform(self.selected.ok_or("Select an object")?)?;
        match field {
            0..=2 => transform.position.get(field).copied(),
            3..=5 => transform.size.get(field.saturating_sub(3)).copied(),
            6 => Some(transform.yaw_degrees),
            11 => Some(transform.pitch_degrees),
            12 => Some(transform.roll_degrees),
            _ => None,
        }
        .ok_or_else(|| "Unknown transform field".into())
    }

    fn selected_hood(
        &self,
    ) -> Result<
        (
            document::ObjectId,
            crate::engine::props::extractor_hood::Duct,
        ),
        String,
    > {
        let Some(id @ document::ObjectId::Prop(index)) = self.selected else {
            return Err("Select a Home Extractor Hood first".into());
        };
        let duct = self
            .document
            .as_ref()
            .and_then(|doc| doc.level().props.get(index))
            .and_then(crate::engine::props::extractor_hood::duct)
            .ok_or("Select a Home Extractor Hood first")?;
        Ok((id, duct))
    }

    fn set_chimney_height(&mut self, value: f32) -> Result<(), String> {
        let (id, _) = self.selected_hood()?;
        if !self.editable(id) {
            return Err("Unlock and show the hood first".into());
        }
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let mut candidate = doc.raw().clone();
        let object = document::objects::object_mut(&mut candidate, id)?;
        drop(object.insert("chimney_height".into(), serde_json::Value::from(value)));
        self.check_focused_edit(&candidate)?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .accept_edit(candidate)?;
        self.changed();
        self.status = "Chimney height updated. Cmd/Ctrl Z to undo.".into();
        Ok(())
    }

    fn selected_wall(&self) -> Result<&WallDef, String> {
        let Some(document::ObjectId::Wall(index)) = self.selected else {
            return Err("Select a wall first".into());
        };
        self.document
            .as_ref()
            .and_then(|doc| doc.level().walls.get(index))
            .ok_or_else(|| "Select a wall first".into())
    }

    fn edit_wall_at(
        &mut self,
        coordinate: f32,
        opening: Option<DoorwayPlacement>,
    ) -> Result<(), String> {
        let Some(id @ document::ObjectId::Wall(index)) = self.selected else {
            return Err("Select a wall first".into());
        };
        if !self.editable(id) {
            return Err("Unlock and show the wall first".into());
        }
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let (candidate, selection) = if let Some(placement) = opening {
            let wall = self.selected_wall()?;
            let offset = coordinate - wall_origin(wall);
            if !(0.0..=wall.length()).contains(&offset) {
                return Err("Choose a coordinate on the selected wall.".into());
            }
            doc.doorway_candidate(index, DoorwayTarget::WallFace(offset), placement)?
        } else {
            doc.wall_split_candidate(index, coordinate)?
        };
        self.check_focused_edit(&candidate)?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .accept_edit(candidate)?;
        self.selected = Some(selection);
        self.changed();
        self.status = if opening.is_some() {
            "Opening placed. Cmd/Ctrl Z undoes the entire edit."
        } else {
            "Wall split in one undo step; the higher-coordinate piece is selected."
        }
        .into();
        Ok(())
    }

    fn apply_room_edge(
        &mut self,
        edge: document::room_resize::Edge,
        value: f32,
    ) -> Result<(), String> {
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let candidate = doc.prepare_candidate(doc.room_edge_raw(
            self.selected.ok_or("Select a room")?,
            edge,
            value,
        )?)?;
        self.check_focused_edit(candidate.raw())?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .commit_candidate(candidate)?;
        self.changed();
        self.status = "Room edge applied as one undo step.".into();
        Ok(())
    }

    fn apply_field(&mut self, field: usize, value: f32) -> Result<(), String> {
        if !value.is_finite() {
            return Err("Enter a finite number".into());
        }
        if field == document::wall_edit::SPLIT_FIELD {
            return self.edit_wall_at(value, None);
        }
        if let Some((_, _, placement)) = opening_control(field) {
            return self.edit_wall_at(value, Some(placement));
        }
        if field == CHIMNEY_HEIGHT_FIELD {
            return self.set_chimney_height(value);
        }
        if field == crate::editor::tools::escalators::LENGTH_FIELD {
            return self.set_escalator_length(value);
        }
        if field >= 100 {
            return self.apply_gameplay_number(field, value);
        }
        if let Some(edge) = document::room_resize::Edge::from_field(field) {
            return self.apply_room_edge(edge, value);
        }
        // An exact coordinate is authoritative. Nudges already add the active
        // step, preserving any intentional offset from the world grid.
        if (7..=10).contains(&field) {
            if field >= 9 && value <= 0.0 {
                return Err("Opening width and depth must be positive".into());
            }
            *self
                .opening_rect
                .as_mut()
                .and_then(|rect| rect.get_mut(field.saturating_sub(7)))
                .ok_or("Open room shape tools first")? = value;
            return Ok(());
        }
        let id = self.selected.ok_or("Select an object")?;
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let mut transform = doc.transform(id)?;
        match field {
            0..=2 => {
                *transform
                    .position
                    .get_mut(field)
                    .ok_or("Invalid position axis")? = value;
            }
            3..=5 => {
                *transform
                    .size
                    .get_mut(field.saturating_sub(3))
                    .ok_or("Invalid size axis")? = value;
            }
            6 => transform.yaw_degrees = value,
            11 => transform.pitch_degrees = value,
            12 => transform.roll_degrees = value,
            _ => return Err("Unknown transform field".into()),
        }
        if matches!(id, document::ObjectId::Pillar(_)) && matches!(field, 3 | 5) {
            transform.size[0] = value;
            transform.size[2] = value;
        }
        if let document::ObjectId::Decal(index) = id
            && doc
                .level()
                .decals
                .get(index)
                .is_some_and(|d| d.material.starts_with("collection:sign_"))
        {
            if field == 3 {
                transform.size[1] = value / 4.0;
            }
            if field == 4 {
                transform.size[0] = value * 4.0;
            }
        }
        if matches!(id, document::ObjectId::Prop(_)) && (3..=5).contains(&field) {
            transform.size = [value; 3];
        }
        let candidate = doc.prepare_placement(id, transform, Some(&self.catalog))?;
        self.check_focused_edit(candidate.raw())?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .commit_candidate(candidate)?;
        self.changed();
        self.status = "Transform updated. Cmd/Ctrl Z to undo.".into();
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Only numeric entry owns these text keys. Tab, button activation and pointer events use normal focus routing."
    )]
    pub(super) fn numeric_event(&mut self, event: &Event) -> bool {
        let button_focused = matches!(
            self.focused_action(),
            Some(Action::NumberApply | Action::NumberCancel)
        );
        let Some(Popup::Number {
            field: _,
            value,
            touched,
            error,
        }) = &mut self.popup
        else {
            return false;
        };
        match event {
            Event::TextInput { text, .. } => {
                if !text.is_empty()
                    && !text.chars().any(char::is_control)
                    && value.len().saturating_add(text.len()) <= 64
                {
                    value.push_str(text);
                    *touched = true;
                    *error = None;
                }
            }
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                ..
            } => {
                *touched |= value.pop().is_some();
                *error = None;
            }
            Event::KeyDown {
                keycode: Some(Keycode::A),
                keymod,
                ..
            } if command(*keymod) => {
                *touched |= !value.is_empty();
                value.clear();
                *error = None;
            }
            Event::KeyDown {
                keycode: Some(key @ (Keycode::Escape | Keycode::Return)),
                repeat: false,
                ..
            } => {
                if *key == Keycode::Return && button_focused {
                    return false;
                }
                let action = if *key == Keycode::Escape {
                    Action::NumberCancel
                } else {
                    Action::NumberApply
                };
                if let Err(message) = self.number_action(action) {
                    self.report(Err(message));
                }
                return true;
            }
            _ => return false,
        }
        self.ui_focus = None;
        true
    }

    pub(in crate::editor) fn number_action(&mut self, action: Action) -> Result<bool, String> {
        let Some(Popup::Number {
            field,
            value,
            touched,
            error: _,
        }) = &self.popup
        else {
            return Err("Reopen the numeric field before applying a value.".into());
        };
        if action == Action::NumberCancel {
            self.close_number(*field);
        } else if action == Action::NumberApply {
            self.apply_number(*field, value.parse::<f32>(), *touched);
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn close_number(&mut self, field: usize) {
        self.popup = if field >= 100 && !self.dock.numeric {
            Some(Popup::Gameplay { page: 0 })
        } else if (7..=10).contains(&field) {
            Some(Popup::Shape)
        } else {
            None
        };
    }
    fn apply_number(
        &mut self,
        field: usize,
        parsed: Result<f32, std::num::ParseFloatError>,
        touched: bool,
    ) {
        let applied = parsed
            .map_err(|_error| "Enter a finite number such as 2.5.".to_string())
            .and_then(|number| {
                // Closing an untouched value field leaves the authored value intact.
                // Tool arguments such as the wall split midpoint still execute on Enter.
                if !touched
                    && number.is_finite()
                    && matches!(field, 0..=12 | CHIMNEY_HEIGHT_FIELD | 100..)
                {
                    Ok(())
                } else {
                    self.apply_field(field, number)
                }
            });
        match applied {
            Ok(()) => self.close_number(field),
            Err(message) => {
                if let Some(Popup::Number {
                    field: _,
                    value: _,
                    touched: _,
                    error,
                }) = &mut self.popup
                {
                    crate::engine::logging::warn(&message);
                    *error = Some(message);
                } else {
                    self.report(Err(message));
                }
            }
        }
    }
}

pub(in crate::editor) const CHIMNEY_HEIGHT_FIELD: usize = 26;

// Use the ordinary numeric argument sheet and the same checked placement
// operations as a wall-face click. The two arch profiles never fit a leaf.
pub(in crate::editor) const OPENING_CONTROLS: [(usize, &str, DoorwayPlacement); 4] = [
    (27, "Arch", DoorwayPlacement::Arched(OpeningShape::Arch)),
    (
        28,
        "Floor arch",
        DoorwayPlacement::Arched(OpeningShape::FloorArch),
    ),
    (29, "Doorway", DoorwayPlacement::Rectangular),
    (30, "Door", DoorwayPlacement::WithLeaf),
];

pub(super) fn opening_control(field: usize) -> Option<(usize, &'static str, DoorwayPlacement)> {
    OPENING_CONTROLS
        .into_iter()
        .find(|(index, _, _)| *index == field)
}

fn wall_origin(wall: &WallDef) -> f32 {
    let (x, z) = wall.length_origin();
    match wall.axis() {
        WallAxis::X => x,
        WallAxis::Z => z,
    }
}
