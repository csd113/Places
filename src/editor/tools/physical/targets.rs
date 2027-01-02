//! Stable paths are relative to the prop draft. Indices are zero-based and
//! follow the actual ordered draft, including insertions before Apply.
use super::{App, Axis, Command, Draft, Field, Flag, List, Mechanism, Page, Popup, Shape};
use crate::engine::level::LightShapeKind;
use crate::engine::physics::BodyMotion;

impl Axis {
    const fn coordinate(self) -> &'static str {
        match self {
            Self::X => "x",
            Self::Y => "y",
            Self::Z => "z",
        }
    }
    const fn channel(self) -> &'static str {
        match self {
            Self::X => "r",
            Self::Y => "g",
            Self::Z => "b",
        }
    }
}

impl Page {
    const fn key(self) -> &'static str {
        match self {
            Self::Body => "Body",
            Self::Contacts => "Contacts",
            Self::Collider => "Collider",
            Self::Part => "Part",
            Self::Water => "Water",
            Self::Model => "Model",
            Self::Materials => "Materials",
            Self::Lights => "Lights",
            Self::Source => "Source",
            Self::Mechanism => "Mechanism",
        }
    }
}

impl Shape {
    const fn key(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic",
            Self::Installed => "Installed",
            Self::Box => "Box",
            Self::Sphere => "Sphere",
            Self::Cylinder => "Cylinder",
            Self::Hull => "Hull",
            Self::Compound => "Compound",
        }
    }
}

impl Command {
    pub(in crate::editor) fn target(self, app: &App) -> Option<String> {
        let Some(Popup::Physical(draft)) = &app.popup else {
            return None;
        };
        Some(match self {
            Self::Open | Self::Check | Self::Apply | Self::Back => return None,
            Self::Mechanism(action) => draft.mechanism_path(action)?,
            Self::Page(page) => page.key().into(),
            Self::Motion(None) => "Scenery".into(),
            Self::Motion(Some(BodyMotion::Dynamic)) => "Dynamic".into(),
            Self::Motion(Some(BodyMotion::Kinematic)) => "Kinematic".into(),
            Self::Motion(Some(BodyMotion::Fixed)) => "Fixed".into(),
            Self::Shape(shape) => shape.key().into(),
            Self::Primitive(shape) => format!("{}.shape:{}", draft.part_path(), shape.key()),
            Self::Input(field) => draft.field_path(field),
            Self::Toggle(flag) => draft.flag_path(flag),
            Self::Next(list) | Self::Previous(list) | Self::Add(list) | Self::Remove(list) => {
                draft.list_path(list)
            }
            Self::LightShape(shape) => {
                let kind = match shape {
                    LightShapeKind::Point => "Point",
                    LightShapeKind::Rect => "Rect",
                    LightShapeKind::Line => "Line",
                };
                format!("{}.shape:{kind}", draft.light_path())
            }
            Self::Falloff => format!("{}.falloff", draft.light_path()),
            Self::ColorDefault => format!("{}.color", draft.light_path()),
            Self::Projection => draft.shape_path(),
            Self::Browse => draft.list_path(if draft.page == Page::Model {
                List::Texture
            } else {
                List::Material
            }),
            Self::Choose(index) => draft.browser_page(app)?.0.get(index)?.clone(),
        })
    }
}

impl Draft {
    pub(in crate::editor) fn context(&self) -> serde_json::Value {
        use crate::engine::level::{AnimatedDoorBox, MAX_PROP_LIGHTS};
        use crate::engine::physics::config;
        use serde_json::json;

        let selection = |path: String, index: usize, count: usize, min: usize, limit: usize| {
            json!({
                "path": (index < count).then_some(path),
                "index": (index < count).then_some(index),
                "count": count, "index_range": count.checked_sub(1).map(|last| [0,last]),
                "count_range": [min,limit]
            })
        };
        let slot = usize::from(self.slot);
        let bounds = AnimatedDoorBox::MAX_LOCAL_M;
        json!({
            "kind": "physical", "target": format!("props:{}", self.handle.serial()),
            "revision": self.revision.sequence(), "page": self.page.key(),
            "model": self.model.id, "index_base": 0_usize,
            "editing": self.active.as_ref().map(|input| self.field_path(input.field)),
            "box": self.properties.animated_door.as_ref().map(|door|
                selection(self.box_path(),self.contact_index,door.contacts.len(),1,Mechanism::BOX_LIMIT)),
            "box_limits_m": self.properties.animated_door.as_ref().map(|_| json!({
                "center":[-bounds,bounds], "size":{"above":0.0_f32,"max":bounds}
            })),
            "part":self.parts().ok().map(|parts| selection(self.part_path(),self.part,parts.len(),1,config::MAX_COMPOUND_PARTS)),
            "point":self.points().ok().map(|points| selection(self.list_path(List::Point),self.point,points.len(),4,config::MAX_HULL_POINTS)),
            "source":selection(self.light_path(),self.light,self.properties.lights.len(),0,MAX_PROP_LIGHTS),
            "material": selection(self.list_path(List::Material),slot,self.model.slots,self.model.slots,self.model.slots),
            "picker":self.picker.as_ref().map(|_| self.list_path(if self.browsing_skins() { List::Texture } else { List::Material })),
        })
    }

    fn part_path(&self) -> String {
        format!("physics.shape.parts[{}]", self.part)
    }
    fn shape_path(&self) -> String {
        if self.parts().is_ok() {
            format!("{}.shape", self.part_path())
        } else {
            "physics.shape".into()
        }
    }
    fn light_path(&self) -> String {
        format!("lights[{}]", self.light)
    }
    fn box_path(&self) -> String {
        format!("animated_door.boxes[{}]", self.contact_index)
    }
    fn emission_path(&self) -> String {
        format!("emission_overrides[{}]", self.slot)
    }

    fn mechanism_path(&self, action: Mechanism) -> Option<String> {
        Some(match action {
            Mechanism::Inspect => return None,
            Mechanism::Clip(_) => "animated_door.clip".into(),
            Mechanism::Contact(_) | Mechanism::Remove | Mechanism::Duplicate => self.box_path(),
            Mechanism::Node(_) => format!("{}.node", self.box_path()),
            Mechanism::Grounding => format!("{}.grounding", self.box_path()),
            Mechanism::Open => "animated_door.initial_open".into(),
            Mechanism::Lock => "animated_door.locked".into(),
            Mechanism::Power => "electrical_panel.initially_on".into(),
        })
    }

    fn list_path(&self, list: List) -> String {
        match list {
            List::Part => self.part_path(),
            List::Point => format!("{}.points[{}]", self.shape_path(), self.point),
            List::Slot => format!("materials[{}]", self.slot),
            List::Material => format!("material_overrides[{}]", self.slot),
            List::Texture => "character_texture".into(),
            List::Light => self.light_path(),
            List::Group => "physics.reset_group".into(),
        }
    }

    fn flag_path(&self, flag: Flag) -> String {
        match flag {
            Flag::Size => "size".into(),
            Flag::Solid => "solid".into(),
            Flag::Occludes => "occludes".into(),
            Flag::Pickup
                if self
                    .body()
                    .is_ok_and(|body| body.motion == BodyMotion::Fixed) =>
            {
                "editor_locked_pickup".into()
            }
            Flag::Pickup => "physics.pickup".into(),
            Flag::NpcOnly => "physics.npc_only_movement".into(),
            Flag::Drag => "physics.water".into(),
            Flag::Float => "float".into(),
            Flag::Span => "span".into(),
            Flag::Emission => self.emission_path(),
            Flag::LightPower => format!("{}.enabled", self.light_path()),
            Flag::Caustics => format!("{}.caustics", self.light_path()),
        }
    }

    fn field_path(&self, field: Field) -> String {
        match field {
            Field::Name => "display_name".into(),
            Field::Mass => "physics.mass_kg".into(),
            Field::Friction => "physics.friction".into(),
            Field::Bounce => "physics.restitution".into(),
            Field::LinearDamping => "physics.linear_damping".into(),
            Field::AngularDamping => "physics.angular_damping".into(),
            Field::Group => self.list_path(List::Group),
            Field::Size(axis) => format!("size.{}", axis.coordinate()),
            Field::ContactCenter(axis) => {
                format!("{}.center.{}", self.box_path(), axis.coordinate())
            }
            Field::ContactSize(axis) => format!("{}.size.{}", self.box_path(), axis.coordinate()),
            Field::Half(axis) => {
                format!("{}.half_extents.{}", self.shape_path(), axis.coordinate())
            }
            Field::Offset(axis) => format!("{}.offset.{}", self.part_path(), axis.coordinate()),
            Field::Point(axis) => format!("{}.{}", self.list_path(List::Point), axis.coordinate()),
            Field::Radius => format!("{}.radius", self.shape_path()),
            Field::HalfHeight => format!("{}.half_height", self.shape_path()),
            Field::Volume => "physics.water.displaced_volume_m3".into(),
            Field::LinearDrag => "physics.water.linear_drag".into(),
            Field::AngularDrag => "physics.water.angular_drag".into(),
            Field::DraftDepth => "float.draft".into(),
            Field::Bob => "float.bob".into(),
            Field::BobSeconds => "float.bob_seconds".into(),
            Field::Heel => "float.heel_degrees".into(),
            Field::HeelSeconds => "float.heel_seconds".into(),
            Field::Phase => "float.phase".into(),
            Field::SourceLength => "span.source_length".into(),
            Field::Length => "span.length".into(),
            Field::Rise => "span.rise".into(),
            Field::Chimney => "chimney_height".into(),
            Field::Texture => self.list_path(List::Texture),
            Field::Slot => self.list_path(List::Slot),
            Field::Material => self.list_path(List::Material),
            Field::EmissionColor(axis) => {
                format!("{}.color.{}", self.emission_path(), axis.channel())
            }
            Field::Emission => format!("{}.intensity", self.emission_path()),
            Field::LightOffset(axis) => {
                format!("{}.offset.{}", self.light_path(), axis.coordinate())
            }
            Field::LightAngle => format!("{}.rotation_degrees", self.light_path()),
            Field::LightColor(axis) => format!("{}.color.{}", self.light_path(), axis.channel()),
            Field::Intensity => format!("{}.intensity", self.light_path()),
            Field::Range => format!("{}.range", self.light_path()),
            Field::HalfWidth => format!("{}.half_width", self.light_path()),
            Field::HalfDepth => format!("{}.half_depth", self.light_path()),
            Field::LightLength => format!("{}.length", self.light_path()),
        }
    }
}
