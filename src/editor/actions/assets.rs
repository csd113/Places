//! A catalog selection is presentation state. Only a named action edits the scene.

use crate::editor::{
    App,
    actions::Popup,
    actions::gameplay::GameplayChoice,
    browser::RoomSurface,
    document::{
        ObjectId,
        mounting::{FixturePlacement, fixture_mount},
        wall_edit::WallSide,
    },
    tools::construction::{PlacementAsset, Tool},
    ui::dock::{Catalog, Tab},
};
use crate::engine::level::{DoorKind, LightMount};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Operation {
    Place,
    Apply,
    Replace,
}

impl Operation {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Place => "Place",
            Self::Apply => "Apply",
            Self::Replace => "Replace",
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::editor) enum MaterialTarget {
    Surface,
    Ceiling,
    WallFace(ObjectId, WallSide),
}

pub(in crate::editor) fn wall_faces(
    level: &crate::engine::level::LevelDef,
    id: ObjectId,
) -> Option<(
    &'static [WallSide],
    &std::collections::HashMap<String, String>,
)> {
    use WallSide::{East, End, Left, North, Right, South, Start, Top, West};
    if let ObjectId::WallSegment(index) = id {
        return Some((
            &[Left, Right, Start, End, Top],
            &level.wall_segments.get(index)?.faces,
        ));
    }
    let ObjectId::Wall(index) = id else {
        return None;
    };
    let wall = level.walls.get(index)?;
    let faces: &'static [WallSide] = match wall.axis() {
        crate::engine::level::WallAxis::X => &[North, South],
        crate::engine::level::WallAxis::Z => &[West, East],
    };
    Some((faces, &wall.faces))
}

#[derive(Clone, Copy)]
enum Use {
    PlaceProp,
    PlaceFixture,
    PlaceLeaf(DoorKind),
    ReplaceProp(ObjectId),
    ApplyFixture(ObjectId),
    ApplyLeaf(ObjectId),
    ApplyMaterial(ObjectId, MaterialTarget),
}

impl App {
    pub(in crate::editor) const fn asset_catalog(&self) -> Option<Catalog> {
        match self.popup {
            None => Some(self.dock.catalog),
            Some(Popup::Library {
                materials,
                page: _,
                wall_side: _,
            }) => Some(if materials {
                Catalog::Materials
            } else {
                Catalog::Models
            }),
            Some(Popup::DoorAssets) => Some(Catalog::Doors),
            Some(Popup::GameplayChoices {
                choice: GameplayChoice::Fixture,
                page: _,
            }) => Some(Catalog::Fixtures),
            _ => None,
        }
    }

    pub(in crate::editor) fn chosen_asset(&self) -> Option<&str> {
        if self.popup.is_none() {
            self.browser.dock_choice(self.dock.catalog)
        } else {
            self.browser.popup_choice.as_deref()
        }
    }

    pub(in crate::editor) fn chosen_prop(&self) -> Option<&str> {
        self.browser.dock_choice(Catalog::Models)
    }

    pub(in crate::editor) fn choose_catalog_tile(&mut self, index: usize) -> Result<(), String> {
        let catalog = self.asset_catalog().ok_or("Open an asset chooser first")?;
        let id = self
            .browser_page()
            .and_then(|(ids, _)| ids.get(index).cloned())
            .ok_or("Asset selection expired")?;
        if self.popup.is_none() {
            self.browser.choose_dock(catalog, id);
        } else {
            self.browser.popup_choice = Some(id);
        }
        Ok(())
    }

    pub(in crate::editor) const fn material_target(&self) -> MaterialTarget {
        if let Some(Popup::Library {
            wall_side: Some((index, side)),
            materials: _,
            page: _,
        }) = self.popup
        {
            MaterialTarget::WallFace(index, side)
        } else if matches!(self.selected, Some(ObjectId::Room(_)))
            && if self.popup.is_some() {
                matches!(self.browser.room_surface, RoomSurface::Ceiling)
            } else {
                matches!(self.dock.tab, Tab::Assets)
                    && matches!(self.dock.room_surface, RoomSurface::Ceiling)
            }
        {
            MaterialTarget::Ceiling
        } else {
            MaterialTarget::Surface
        }
    }

    pub(in crate::editor) fn asset_operations(&self) -> &'static [Operation] {
        match self.asset_catalog() {
            Some(Catalog::Models) => &[Operation::Place, Operation::Replace],
            Some(Catalog::Materials) => &[Operation::Apply],
            Some(Catalog::Fixtures) => &[Operation::Place, Operation::Apply],
            Some(Catalog::Doors) => match self.chosen_asset() {
                Some(id) if door_style(id).is_none() => &[Operation::Place],
                _ => &[Operation::Place, Operation::Apply],
            },
            None => &[],
        }
    }

    pub(in crate::editor) fn asset_target(
        &self,
        operation: Operation,
    ) -> Result<String, &'static str> {
        let (id, use_asset) = self.asset_use(operation)?;
        let target = match use_asset {
            Use::PlaceProp => match id {
                crate::engine::electrical_panel::MODEL
                | crate::editor::tools::lighting::WALL_SWITCH => "Solid wall face",
                crate::engine::escalator::MODEL => "Two landings",
                _ => "Click a floor",
            }
            .into(),
            Use::PlaceFixture => if fixture_mount(id) == LightMount::Wall {
                "Solid wall face"
            } else {
                "Room ceiling"
            }
            .into(),
            Use::PlaceLeaf(_) => "Wall or doorway".into(),
            Use::ReplaceProp(target) | Use::ApplyFixture(target) | Use::ApplyLeaf(target) => {
                self.asset_object_label(target)?.into()
            }
            Use::ApplyMaterial(target, surface) => {
                let object = self.asset_object_label(target)?;
                match surface {
                    MaterialTarget::Surface => object.into(),
                    MaterialTarget::Ceiling => format!("{object} ceiling"),
                    MaterialTarget::WallFace(_, side) => format!("{object} {} face", side.label()),
                }
            }
        };
        Ok(target)
    }

    pub(in crate::editor) fn asset_assigned(&self, id: &str) -> bool {
        let (Some(catalog), Some(selected), Some(doc)) =
            (self.asset_catalog(), self.selected, &self.document)
        else {
            return false;
        };
        let (key, record_index) = selected.collection();
        let Some(record) = doc
            .raw()
            .get(key)
            .and_then(|entries| entries.get(record_index))
        else {
            return false;
        };
        match (catalog, selected) {
            (Catalog::Models, ObjectId::Prop(_)) => {
                record.get("model").and_then(serde_json::Value::as_str) == Some(id)
            }
            (Catalog::Fixtures, ObjectId::Light(index)) => doc
                .level()
                .ceiling_lights
                .get(index)
                .is_some_and(|light| light.fixture == id && light.mount == fixture_mount(id)),
            (Catalog::Doors, ObjectId::Door(index)) => door_style(id).is_some_and(|style| {
                doc.level()
                    .doors
                    .get(index)
                    .is_some_and(|door| door.kind == style)
            }),
            (Catalog::Materials, _) => {
                let material = match self.material_target() {
                    MaterialTarget::Surface => record.get("material"),
                    MaterialTarget::Ceiling => record.get("ceiling_material"),
                    MaterialTarget::WallFace(wall, side) if selected == wall => {
                        record.get("faces").and_then(|faces| faces.get(side.key()))
                    }
                    MaterialTarget::WallFace(..) => None,
                };
                material.and_then(serde_json::Value::as_str) == Some(id)
            }
            _ => false,
        }
    }

    pub(in crate::editor) fn perform_asset_action(
        &mut self,
        operation: Operation,
    ) -> Result<(), String> {
        let (id, use_asset) = self.asset_use(operation)?;
        let choice = id.to_owned();
        let document = self.document.as_mut().ok_or("Open a project first")?;
        let message = match use_asset {
            Use::PlaceProp => return self.place_catalog_prop(&choice),
            Use::PlaceFixture => {
                return self.start_asset_placement(
                    Tool::Light,
                    PlacementAsset::Fixture(FixturePlacement::new(
                        choice,
                        &self.catalog,
                        |path| self.viewport.placement_model(path),
                    )?),
                );
            }
            Use::PlaceLeaf(style) => {
                return self.start_asset_placement(Tool::Door, PlacementAsset::DoorStyle(style));
            }
            Use::ApplyMaterial(_, MaterialTarget::WallFace(_, _)) => {
                return self.assign_wall_side_material(Some(&choice));
            }
            Use::ReplaceProp(target) => {
                document.set_gameplay_asset(target, &choice, &self.catalog)?;
                "Replaced prop model"
            }
            Use::ApplyFixture(target) => {
                document.set_gameplay_asset(target, &choice, &self.catalog)?;
                "Applied fixture"
            }
            Use::ApplyLeaf(target) => {
                document.set_door_style(
                    target,
                    choice
                        .strip_prefix("editor:door_")
                        .ok_or("Choose a door style")?,
                )?;
                "Applied door style"
            }
            Use::ApplyMaterial(target, surface) => {
                if matches!(surface, MaterialTarget::Ceiling) {
                    document.set_ceiling_material(target, &choice)?;
                } else {
                    document.set_material(target, &choice)?;
                }
                "Applied material"
            }
        };
        self.status = format!("{message}. Cmd/Ctrl Z to undo.");
        if self.popup.is_some() {
            self.popup = if matches!(use_asset, Use::ApplyFixture(_)) {
                Some(Popup::Gameplay { page: 0 })
            } else {
                None
            };
        }
        self.changed();
        Ok(())
    }

    fn asset_use(&self, operation: Operation) -> Result<(&str, Use), &'static str> {
        let doc = self.document.as_ref().ok_or("Open a project")?;
        if self.placement.is_some() || self.escalator.is_some() || self.elevators.mode.is_some() {
            return Err("Finish or cancel draft");
        }
        let catalog = self.asset_catalog().ok_or("Open an asset chooser")?;
        let id = self.chosen_asset().ok_or("Choose an asset")?;
        if operation == Operation::Place {
            return self
                .asset_place(doc, catalog, id)
                .map(|use_asset| (id, use_asset));
        }
        let expected = match catalog {
            Catalog::Materials => "Select a surface",
            Catalog::Models => "Select a prop",
            Catalog::Fixtures => "Select a light",
            Catalog::Doors => "Select a door",
        };
        let target = self.selected.ok_or(expected)?;
        let _label = self.asset_object_label(target)?;
        if !self.editable(target) || !self.focus.included(doc.level(), target) {
            return Err("Show and unlock target");
        }
        let use_asset = match (catalog, operation, target) {
            (Catalog::Materials, Operation::Apply, _) => {
                if self.catalog.material(id).is_none() {
                    return Err("Choose a material");
                }
                let surface = self.material_target();
                let eligible = match surface {
                    MaterialTarget::Surface => {
                        crate::editor::Document::supports_surface_material(target)
                    }
                    MaterialTarget::Ceiling => matches!(target, ObjectId::Room(_)),
                    MaterialTarget::WallFace(wall, side) => {
                        target == wall
                            && wall_faces(doc.level(), wall)
                                .is_some_and(|(sides, _)| sides.contains(&side))
                    }
                };
                if !eligible {
                    return Err(expected);
                }
                Use::ApplyMaterial(target, surface)
            }
            (Catalog::Models, Operation::Replace, ObjectId::Prop(index)) => {
                let _entry = doc.prop_replacement_entry(index, id, &self.catalog)?;
                if id == crate::engine::electrical_panel::MODEL
                    || id == crate::engine::escalator::MODEL
                    || crate::engine::animated_door::preset(id).is_some()
                {
                    return Err("Use Place for this preset");
                }
                if doc
                    .level()
                    .props
                    .get(index)
                    .is_some_and(|prop| prop.electrical_panel.is_some())
                {
                    return Err("Place a new mechanism");
                }
                Use::ReplaceProp(target)
            }
            (Catalog::Fixtures, Operation::Apply, ObjectId::Light(index))
                if self
                    .catalog
                    .get(id)
                    .is_some_and(crate::engine::assets::AssetEntry::is_light) =>
            {
                if fixture_mount(id) == LightMount::Wall
                    && doc
                        .level()
                        .ceiling_lights
                        .get(index)
                        .is_some_and(|light| light.y.is_none())
                {
                    return Err("Set the fixture's height");
                }
                Use::ApplyFixture(target)
            }
            (Catalog::Doors, Operation::Apply, ObjectId::Door(_)) if door_style(id).is_some() => {
                Use::ApplyLeaf(target)
            }
            _ => return Err(expected),
        };
        if self.asset_assigned(id) {
            return Err("Already assigned");
        }
        Ok((id, use_asset))
    }

    fn asset_place(
        &self,
        doc: &crate::editor::Document,
        catalog: Catalog,
        id: &str,
    ) -> Result<Use, &'static str> {
        Ok(match catalog {
            Catalog::Models
                if matches!(
                    id,
                    crate::engine::electrical_panel::MODEL
                        | crate::editor::tools::lighting::WALL_SWITCH
                ) && doc.level().walls.is_empty()
                    && doc.level().wall_segments.is_empty() =>
            {
                return Err("Add a wall");
            }
            Catalog::Models
                if self
                    .catalog
                    .placeable(id)
                    .is_some_and(|entry| entry.size.is_some()) =>
            {
                Use::PlaceProp
            }
            Catalog::Models => return Err("Choose a placeable prop"),
            Catalog::Fixtures
                if self
                    .catalog
                    .get(id)
                    .is_some_and(crate::engine::assets::AssetEntry::is_light) =>
            {
                if fixture_mount(id) == LightMount::Wall
                    && doc.level().walls.is_empty()
                    && doc.level().wall_segments.is_empty()
                {
                    return Err("Add a wall");
                }
                if fixture_mount(id) == LightMount::Ceiling && doc.level().rooms.is_empty() {
                    return Err("Add a room");
                }
                Use::PlaceFixture
            }
            Catalog::Fixtures => return Err("Choose a fixture"),
            Catalog::Doors
                if crate::engine::animated_door::preset(id).is_some()
                    && self.catalog.placeable(id).is_some() =>
            {
                Use::PlaceProp
            }
            Catalog::Doors if doc.level().walls.is_empty() => return Err("Add a wall"),
            Catalog::Doors => Use::PlaceLeaf(door_style(id).ok_or("Choose a door style")?),
            Catalog::Materials => return Err("Apply to a surface"),
        })
    }

    fn asset_object_label(&self, id: ObjectId) -> Result<&str, &'static str> {
        self.document
            .as_ref()
            .and_then(|doc| doc.objects().iter().find(|object| object.id == id))
            .map(|object| object.label.as_str())
            .ok_or("Target no longer exists")
    }
}

fn door_style(id: &str) -> Option<DoorKind> {
    match id {
        "editor:door_interior" => Some(DoorKind::Interior),
        "editor:door_sauna" => Some(DoorKind::Sauna),
        "editor:door_restroom" => Some(DoorKind::Restroom),
        _ => None,
    }
}

impl App {
    pub(in crate::editor) fn library(&self, materials: bool) -> std::rc::Rc<[String]> {
        let choices = self.browser.choices(if materials {
            crate::editor::browser::ChoiceKind::Materials
        } else {
            crate::editor::browser::ChoiceKind::Models
        });
        if matches!(
            self.popup,
            Some(Popup::Library {
                wall_side: Some(_),
                materials: _,
                page: _
            })
        ) {
            return choices
                .iter()
                .filter(|id| {
                    self.catalog
                        .get(id)
                        .is_some_and(|entry| entry.surface.as_deref() == Some("wall"))
                })
                .cloned()
                .collect();
        }
        choices
    }

    pub(super) fn open_physics_prop(&mut self) -> Result<(), String> {
        if self.document.is_none() {
            return Err("Open a project first".into());
        }
        let model = self
            .chosen_prop()
            .ok_or("Choose a model in Assets before opening Physics Prop.")?;
        let options = crate::editor::document::physics_placement::defaults(&self.catalog, model)?;
        self.popup = Some(Popup::PhysicsProp {
            model: model.to_owned(),
            pickup_available: options.allow_pickup,
            options,
        });
        Ok(())
    }

    pub(super) fn place_physics_prop(&mut self) -> Result<(), String> {
        let Some(Popup::PhysicsProp {
            model,
            options,
            pickup_available: _,
        }) = &self.popup
        else {
            return Err("Open the Physics Prop placement sheet first".into());
        };
        let position = self.supported_position(true)?;
        let document = self.document.as_mut().ok_or("Open a project first")?;
        let placed = document.add_physics_prop(position, model, &self.catalog, *options)?;
        self.selected = Some(placed);
        self.popup = None;
        self.status = "Added Physics Prop. Cmd/Ctrl Z to undo.".into();
        self.changed();
        Ok(())
    }

    pub(in crate::editor) fn place_catalog_prop(&mut self, id: &str) -> Result<(), String> {
        match id {
            crate::engine::electrical_panel::MODEL => return self.start_electrical_panel(),
            crate::engine::escalator::MODEL => return self.start_escalator(false),
            _ => {}
        }
        self.start_prop_placement(id)
    }

    pub(in crate::editor) fn assign_wall_side_material(
        &mut self,
        material: Option<&str>,
    ) -> Result<(), String> {
        if self.placement.is_some() || self.escalator.is_some() || self.elevators.mode.is_some() {
            return Err("Finish or cancel placement".into());
        }
        let Some(Popup::Library {
            wall_side: Some((id, side)),
            materials: _,
            page: _,
        }) = self.popup
        else {
            return Err("Open a specific wall side first".into());
        };
        if self.selected != Some(id) || !self.editable(id) {
            return Err("The wall selection changed or is locked or hidden".into());
        }
        let document = self.document.as_mut().ok_or("Open a project first")?;
        if document.set_wall_side_material(id, side, material)? {
            self.changed();
        }
        let name = material.unwrap_or("wall default");
        self.status = format!("{} face uses {name}.", side.label());
        self.popup = None;
        Ok(())
    }
}
