//! Collider editing and a bounded, model-space projection of the actual draft.

mod projection;

use super::{Axis, Command, Field, List, Sheet};
use crate::editor::tools::physical::Shape;
use crate::editor::tools::physical::shape::Primitive;
use crate::editor::ui::{self, ACCENT, INK, MUTED};
use crate::engine::physics::BodyMotion;
use crate::engine::physics::config::{MAX_COMPOUND_PARTS, MAX_HULL_POINTS};

impl Sheet<'_, '_> {
    fn shape_choices(&mut self, y: f32, part: bool) {
        let selected = self.draft.primitive().ok().map(Primitive::kind);
        for (x, kind, label) in [
            (110.0, Shape::Box, "Box"),
            (165.0, Shape::Sphere, "Sphere"),
            (220.0, Shape::Cylinder, "Cylinder"),
            (275.0, Shape::Hull, "Hull"),
        ] {
            let action = if part {
                Command::Primitive(kind)
            } else {
                Command::Shape(kind)
            };
            self.choice(
                [x, y, 51.0],
                label,
                action,
                selected == Some(kind) && self.draft.parts().is_ok() == part,
                true,
            );
        }
    }

    pub(super) fn collider(&mut self) {
        let draft = self.draft;
        let Ok(body) = draft.body() else {
            self.note(
                35.0,
                "Choose a body first. Scenery uses its Solid box for player contacts.",
            );
            return;
        };
        let compound = draft.parts().is_ok();
        self.choice(
            [110.0, 31.0, 68.0],
            "Automatic",
            Command::Shape(Shape::Automatic),
            body.shape.is_none(),
            true,
        );
        self.choice(
            [183.0, 31.0, 68.0],
            "Installed",
            Command::Shape(Shape::Installed),
            body.shape.is_some() && body.shape == draft.model.installed,
            draft.model.installed.is_some(),
        );
        self.choice(
            [256.0, 31.0, 70.0],
            "Compound",
            Command::Shape(Shape::Compound),
            compound,
            true,
        );
        self.shape_choices(53.0, false);
        if compound {
            ui::text_px(
                self.v,
                "Edit each shape in Compound parts.",
                110.0,
                84.0,
                ACCENT,
                216.0,
            );
            ui::text_px(
                self.v,
                "Offsets use the model origin.",
                110.0,
                99.0,
                MUTED,
                216.0,
            );
        } else if body.shape.is_none() {
            let label = if body.motion == BodyMotion::Fixed {
                "No explicit rigid contacts."
            } else {
                "Box follows model bounds."
            };
            ui::text_px(self.v, label, 110.0, 84.0, ACCENT, 216.0);
            ui::text_px(
                self.v,
                "Choose Box for editable dimensions.",
                110.0,
                99.0,
                MUTED,
                216.0,
            );
        } else {
            self.dimensions(80.0);
        }
        self.preview();
        if draft.model.installed.is_none() {
            self.note(
                173.0,
                "This model has no installed collider. Choose a primitive or make a compound.",
            );
        } else {
            self.note(
                173.0,
                "Installed restores the catalog shape. Custom shapes can change pickup balance.",
            );
        }
        self.note(
            189.0,
            "Shape buttons refit from the mesh. Primitive centres follow the measured bounds.",
        );
    }

    pub(super) fn part(&mut self) {
        let draft = self.draft;
        let Ok(parts) = draft.parts() else {
            self.note(
                35.0,
                "Choose Compound on Shape to start with the current primitive and add parts.",
            );
            self.note(
                50.0,
                "A compound supports up to eight positioned boxes, spheres, cylinders or hulls.",
            );
            return;
        };
        self.selector(
            31.0,
            List::Part,
            draft.part,
            parts.len(),
            1,
            MAX_COMPOUND_PARTS,
        );
        self.shape_choices(54.0, true);
        self.coordinates(
            77.0,
            ["Offset X (m)", "Offset Y (m)", "Offset Z (m)"],
            Field::Offset,
        );
        self.dimensions(109.0);
        self.preview();
        self.note(
            174.0,
            "Part offsets use the model origin. Hull coordinates are relative to the part offset.",
        );
        self.note(
            189.0,
            "Keep up to eight non-overlapping parts. Check their fit in both projections.",
        );
    }

    fn selector(
        &mut self,
        y: f32,
        list: List,
        selected: usize,
        count: usize,
        min: usize,
        max: usize,
    ) {
        let name = if list == List::Part { "Part" } else { "Point" };
        let index = selected.saturating_add(1);
        ui::text_px(
            self.v,
            &format!("{name} {index}/{count}"),
            110.0,
            y + 4.5,
            INK,
            61.0,
        );
        self.control([173.0, y, 24.0], "<", Command::Previous(list), count > 1);
        self.control([201.0, y, 24.0], ">", Command::Next(list), count > 1);
        self.control([229.0, y, 41.0], "Add", Command::Add(list), count < max);
        self.control(
            [274.0, y, 52.0],
            "Remove",
            Command::Remove(list),
            count > min,
        );
    }

    fn coordinates(&mut self, y: f32, titles: [&str; 3], field: fn(Axis) -> Field) {
        for ((x, axis), title) in [(110.0, Axis::X), (184.0, Axis::Y), (258.0, Axis::Z)]
            .into_iter()
            .zip(titles)
        {
            self.field([x, y, 68.0], title, field(axis));
        }
    }

    fn dimensions(&mut self, y: f32) {
        let Ok(primitive) = self.draft.primitive() else {
            return;
        };
        match primitive {
            Primitive::Box(_) => {
                self.coordinates(y, ["Half X (m)", "Half Y (m)", "Half Z (m)"], Field::Half);
            }
            Primitive::Sphere(_) => self.field([110.0, y, 105.0], "Radius (m)", Field::Radius),
            Primitive::Cylinder(_, _) => {
                self.field([110.0, y, 105.0], "Radius (m)", Field::Radius);
                self.field([221.0, y, 105.0], "Half height (m)", Field::HalfHeight);
            }
            Primitive::Hull(points) => {
                self.selector(
                    y,
                    List::Point,
                    self.draft.point,
                    points.len(),
                    4,
                    MAX_HULL_POINTS,
                );
                self.coordinates(
                    y + 21.0,
                    ["Point X (m)", "Point Y (m)", "Point Z (m)"],
                    Field::Point,
                );
            }
        }
    }

    fn preview(&mut self) {
        let label = if self.draft.side_view {
            "Front  X/Y   Change"
        } else {
            "Top  X/Z   Change"
        };
        self.control([336.0, 31.0, 128.0], label, Command::Projection, true);
        projection::draw(self.v, self.draft);
        ui::text_px(self.v, "Mesh bounds", 336.0, 149.0, MUTED, 62.0);
        ui::text_px(self.v, "Shape (m)", 401.0, 149.0, ACCENT, 63.0);
    }
}
