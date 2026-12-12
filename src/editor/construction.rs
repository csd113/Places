//! Direct viewport tools: previews are private; each click commits one edit.
use super::{
    App,
    document::{
        ObjectId, ObjectKind, Transform,
        mounting::FixturePlacement,
        wall_edit::{DoorwayPlacement, DoorwayTarget},
    },
    ui::{self, Action, Hit},
};
use crate::engine::{
    level::{DoorKind, LevelSurfaces, LightMount, OpeningShape},
    render::{DrawableSize, Vertex},
};
use glam::Vec3;
use sdl3::{
    event::{Event, WindowEvent},
    keyboard::Keycode,
    mouse::MouseButton,
    video::Window,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tool {
    Tunnel,
    RailPath,
    Wall,
    Doorway,
    ArchedOpening(OpeningShape),
    ArchedPassage(OpeningShape),
    Door,
    Light,
    WallSign,
    ElectricalPanel,
    HordeSpawn {
        wall: usize,
        opening: usize,
        spawn: Option<usize>,
    },
}
impl Tool {
    const fn hint(self) -> &'static str {
        match self {
            Self::Tunnel => "Click two mouth centres on one floor. Preview; Esc cancels.",
            Self::RailPath => "Click the floor to draft a path. Apply to place it.",
            Self::Wall => "Click start, then end. Walls snap to X/Z. Esc cancels.",
            Self::ArchedOpening(_) => "Click a wall to make an arched opening. Esc cancels.",
            Self::ArchedPassage(_) => {
                "Click the two mouths of the passage on one room floor. Esc cancels."
            }
            Self::Doorway => "Click a wall: makes an opening only. Esc cancels.",
            Self::Door => "Click a wall or doorway: fits an interactive door. Esc cancels.",
            Self::WallSign => "Click a wall face to place the sign. Escape cancels.",
            Self::ElectricalPanel => {
                "Click a solid wall to mount the electrical panel. Esc cancels."
            }
            Self::Light => "Click a room floor: light mounts to its ceiling. Esc cancels.",
            Self::HordeSpawn {
                wall: _,
                opening: _,
                spawn: _,
            } => "Point at the exterior floor, then click to place.",
        }
    }

    const fn takes_endpoints(self) -> bool {
        matches!(
            self,
            Self::Wall | Self::Tunnel | Self::ArchedPassage(_) | Self::RailPath
        )
    }

    const fn is_horde_spawn(self) -> bool {
        matches!(
            self,
            Self::HordeSpawn {
                wall: _,
                opening: _,
                spawn: _
            }
        )
    }
}
pub(super) enum PlacementAsset {
    Fixture(FixturePlacement),
    DoorStyle(DoorKind),
}

pub(super) struct Placement {
    points: Vec<[f32; 3]>,
    pub tool: Tool,
    asset: Option<PlacementAsset>,
    start: Option<[f32; 3]>,
    candidate: Option<(serde_json::Value, ObjectId)>,
    pub chain: bool,
    wall_picking: Option<super::viewport::WallPicking>,
    end: Option<[f32; 3]>,
}
impl Placement {
    pub(super) fn checkpoint(&self) -> serde_json::Value {
        serde_json::json!({"tool":format!("{:?}",self.tool),"start":self.start,"end":self.end,"candidate":self.candidate.is_some(),"chain":self.chain})
    }

    fn source_picking(
        &mut self,
        viewport: &super::viewport::Viewport,
    ) -> Option<&super::viewport::WallPicking> {
        if self.wall_picking.is_none() {
            self.wall_picking = viewport.wall_picking();
        }
        self.wall_picking.as_ref()
    }

    fn fixture_floor_point(
        &mut self,
        viewport: &super::viewport::Viewport,
        point: [f32; 2],
    ) -> Result<[f32; 3], &'static str> {
        let picking = self
            .source_picking(viewport)
            .ok_or("Wait for the current scene preview")?;
        let ray = viewport.ray(point).ok_or("Point at a visible room floor")?;
        picking
            .floor_point(ray)
            .map(|hit| hit.to_array())
            .ok_or("Point at a visible room floor; walls, doors and props block the pick")
    }

    fn pick_visible_floor(
        &mut self,
        viewport: &super::viewport::Viewport,
        point: [f32; 2],
    ) -> Option<Result<[f32; 3], &'static str>> {
        if self.tool.is_horde_spawn() {
            return Some(
                viewport
                    .pick_walkable_floor(point)
                    .map(|hit| hit.to_array()),
            );
        }
        if matches!(&self.asset, Some(PlacementAsset::Fixture(fixture)) if fixture.mount == LightMount::Ceiling)
        {
            return Some(self.fixture_floor_point(viewport, point));
        }
        None
    }

    fn wall_target(
        &mut self,
        doc: &super::Document,
        viewport: &super::viewport::Viewport,
        point: [f32; 2],
    ) -> Result<(usize, DoorwayTarget, (Vec3, Vec3)), String> {
        // Keep hover and release on the authoritative scene even after the
        // candidate has added a cutout or installed its own door leaf.
        let picking = self
            .source_picking(viewport)
            .ok_or("Wait for the current scene preview")?;
        let ray = viewport.ray(point).ok_or("Point at a visible wall")?;
        let (index, target) = picking.target(doc.level(), ray)?;
        Ok((index, target, ray))
    }

    fn wall_candidate(
        &mut self,
        doc: &super::Document,
        viewport: &super::viewport::Viewport,
        point: [f32; 2],
        step: Option<f32>,
    ) -> Result<(serde_json::Value, ObjectId), String> {
        let (index, target, _) = self.wall_target(doc, viewport, point)?;
        let snapped = match target {
            DoorwayTarget::WallFace(offset) => DoorwayTarget::WallFace(
                step.map_or(offset, |increment| (offset / increment).round() * increment),
            ),
            DoorwayTarget::Aperture {
                index: _,
                offset: _,
            } => target,
        };
        let placement = if let Some(PlacementAsset::DoorStyle(style)) = self.asset {
            DoorwayPlacement::StyledLeaf(style)
        } else if self.tool == Tool::Door {
            DoorwayPlacement::WithLeaf
        } else if let Tool::ArchedOpening(shape) = self.tool {
            DoorwayPlacement::Arched(shape)
        } else {
            DoorwayPlacement::Rectangular
        };
        doc.doorway_candidate(index, snapped, placement)
    }

    fn light_candidate(
        &mut self,
        doc: &super::Document,
        viewport: &super::viewport::Viewport,
        catalog: &crate::engine::assets::AssetCatalog,
        point: [f32; 2],
        at: [f32; 3],
        step: Option<f32>,
    ) -> Result<(serde_json::Value, ObjectId), String> {
        let Some(PlacementAsset::Fixture(fixture)) = &self.asset else {
            return light_candidate(doc, at);
        };
        if catalog
            .get(&fixture.id)
            .is_none_or(|entry| !entry.is_light())
        {
            return Err("The chosen fixture is no longer in the catalog".into());
        }
        if fixture.mount == LightMount::Ceiling {
            return fixture.ceiling(doc, at, step);
        }
        let (wall, target, ray) = self.wall_target(doc, viewport, point)?;
        if !matches!(target, DoorwayTarget::WallFace(_)) {
            return Err("Point at solid wall beside the opening".into());
        }
        let Some(PlacementAsset::Fixture(wall_fixture)) = &self.asset else {
            return Err("Choose a fixture first".into());
        };
        wall_fixture.wall(doc, wall, ray, step)
    }

    fn hint(&self) -> &'static str {
        if let Some(PlacementAsset::Fixture(fixture)) = &self.asset
            && fixture.mount == LightMount::Wall
        {
            return "Click a solid wall face to mount the fixture. Esc cancels.";
        }
        self.tool.hint()
    }
}
pub(super) struct WallDrag {
    pub id: ObjectId,
    original: Transform,
    candidate: Option<serde_json::Value>,
    anchor: [f32; 3],
    endpoint: Option<bool>,
}
pub(super) fn floor_point(app: &App, point: [f32; 2], height: f32) -> Option<[f32; 3]> {
    let (origin, direction) = app.viewport.ray(point)?;
    if direction.y.abs() < 0.0001 {
        return None;
    }
    let distance = (height - origin.y) / direction.y;
    if !(0.0..=500.0).contains(&distance) {
        return None;
    }
    Some([
        direction.x.mul_add(distance, origin.x),
        height,
        direction.z.mul_add(distance, origin.z),
    ])
}
impl App {
    pub(super) fn start_placement(&mut self, tool: Tool) -> Result<(), String> {
        self.begin_placement(tool, None)
    }

    pub(super) fn start_asset_placement(
        &mut self,
        tool: Tool,
        asset: PlacementAsset,
    ) -> Result<(), String> {
        self.begin_placement(tool, Some(asset))
    }

    fn begin_placement(&mut self, tool: Tool, asset: Option<PlacementAsset>) -> Result<(), String> {
        self.elevators.mode = None;
        let document = self
            .document
            .as_ref()
            .ok_or("Open or create a project first")?;
        if tool == Tool::Door && document.level().walls.is_empty() {
            return Err("Add a wall first, then use Door to cut an opening and fit a door.".into());
        }
        if let Tool::HordeSpawn {
            wall,
            opening,
            spawn,
        } = tool
        {
            let _entry = document.horde_spawn_entry(wall, opening, spawn)?;
            self.focus.hidden[3] = false;
        }
        self.popup = None;
        self.focus.isolated = None;
        if matches!(&asset, Some(PlacementAsset::Fixture(fixture)) if fixture.mount == LightMount::Wall)
        {
            self.focus.hidden[0] = false;
        }
        let layer = if tool == Tool::Light { 2 } else { 0 };
        if let Some(hidden) = self.focus.hidden.get_mut(layer) {
            *hidden = false;
        }
        self.cancel_placement();
        let placement = Placement {
            points: Vec::new(),
            tool,
            asset,
            start: None,
            candidate: None,
            chain: false,
            wall_picking: None,
            end: None,
        };
        self.status = placement.hint().into();
        self.placement = Some(placement);
        Ok(())
    }
    pub(super) fn retire_construction(&mut self) {
        let escalator = self.escalator.take().is_some();
        if self.placement.take().is_some() || escalator {
            self.viewport.highlight(None, &[]);
        }
        self.wall_drag = None;
    }

    pub(super) fn cancel_placement(&mut self) {
        self.retire_construction();
        self.changed();
    }
    pub(super) fn discard_placement(&mut self) {
        let status = match self.placement.as_ref().map(|p| p.tool) {
            Some(Tool::RailPath) => "Railing draft discarded. Nothing was placed or added to Undo.",
            Some(Tool::Wall) if self.placement.as_ref().is_some_and(|p| p.chain) => {
                "Wall chain ended. Placed segments remain in Undo history."
            }
            _ => "Placement cancelled.",
        };
        self.cancel_placement();
        self.status = status.into();
    }

    pub(super) fn placement_floor(&self) -> f32 {
        let Some(doc) = &self.document else {
            return 0.0;
        };
        self.placement
            .as_ref()
            .and_then(|p| p.start)
            .map(|s| s[1])
            .or_else(|| {
                self.selected.and_then(|id| match id {
                    ObjectId::Room(i) => doc.level().rooms.get(i).map(|r| r.floor_y),
                    ObjectId::Wall(i) => doc.level().walls.get(i).map(|w| w.y),
                    ObjectId::Decal(_)
                    | ObjectId::Column(_)
                    | ObjectId::Pillar(_)
                    | ObjectId::ArcWall(_)
                    | ObjectId::Prop(_)
                    | ObjectId::Ramp(_)
                    | ObjectId::FloorRegion(_)
                    | ObjectId::Light(_)
                    | ObjectId::Audio(_)
                    | ObjectId::Door(_)
                    | ObjectId::Trigger(_)
                    | ObjectId::FogRegion(_)
                    | ObjectId::GroundFog(_)
                    | ObjectId::SpawnPoint(_) => None,
                })
            })
            .unwrap_or_else(|| {
                LevelSurfaces::new(doc.level())
                    .floor_y_at(self.viewport.target()[0], self.viewport.target()[2])
                    .unwrap_or(0.0)
            })
    }

    fn placement_position(&mut self, point: [f32; 2]) -> Option<[f32; 3]> {
        if let Some(placement) = &mut self.placement
            && placement.tool == Tool::RailPath
        {
            if placement.wall_picking.is_none() {
                placement.wall_picking = self.viewport.wall_picking();
            }
            let picked = placement.wall_picking.as_ref().and_then(|scene| {
                scene.railing_floor(
                    self.document.as_ref()?.level(),
                    self.viewport.ray(point)?,
                    self.view.snap.then_some(self.step),
                )
            });
            if picked.is_none() {
                self.placement_error(super::railings::FOOTING_CUE);
            }
            return picked;
        }
        if let Some(picked) = self
            .placement
            .as_mut()
            .and_then(|placement| placement.pick_visible_floor(&self.viewport, point))
        {
            return match picked {
                Ok(hit) => Some(hit),
                Err(error) => {
                    self.placement_error(error);
                    None
                }
            };
        }
        if self.placement.as_ref().is_some_and(|p| {
            matches!(&p.asset, Some(PlacementAsset::Fixture(fixture)) if fixture.mount == LightMount::Wall) || matches!(
                p.tool,
                Tool::Door
                    | Tool::Doorway
                    | Tool::ArchedOpening(_)
                    | Tool::WallSign
                    | Tool::ElectricalPanel
            )
        }) {
            return Some(self.viewport.target());
        }
        let doc = self.document.as_ref()?;
        let floor = self.placement_floor();
        let mut at = floor_point(self, point, floor)?;
        if self.view.snap {
            at[0] = (at[0] / self.step).round() * self.step;
            at[2] = (at[2] / self.step).round() * self.step;
            let mut nearest = None;
            for wall in &doc.level().walls {
                if (wall.y - floor).abs() > 0.05 {
                    continue;
                }
                for end in super::document::wall_edit::endpoints(wall) {
                    let d = (end[0] - at[0]).hypot(end[2] - at[2]);
                    if d < self.step.max(0.2) * 0.75 && nearest.is_none_or(|(_, best)| d < best) {
                        nearest = Some((end, d));
                    }
                }
            }
            if let Some((end, _)) = nearest {
                at = [end[0], floor, end[2]];
            }
        }
        Some(at)
    }

    fn update_placement(&mut self, point: [f32; 2]) {
        let Some(at) = self.placement_position(point) else {
            return;
        };
        let (Some(placement), Some(doc)) = (&mut self.placement, &self.document) else {
            return;
        };
        let (tool, start_point) = (placement.tool, placement.start);
        if tool.takes_endpoints() && start_point.is_none() {
            self.viewport.highlight(
                Some(crate::engine::spatial::Aabb {
                    min: [at[0] - 0.1, at[1], at[2] - 0.1],
                    max: [at[0] + 0.1, at[1] + 0.2, at[2] + 0.1],
                }),
                &[],
            );
            return;
        }
        let start = start_point.unwrap_or(at);
        let step = self.view.snap.then_some(self.step);
        let result = match tool {
            Tool::RailPath => {
                placement.end = Some(at);
                super::railings::candidate(doc, start, &placement.points, at)
            }
            Tool::Wall | Tool::Tunnel | Tool::ArchedPassage(_) => {
                let mut end = at;
                if (end[0] - start[0]).abs() >= (end[2] - start[2]).abs() {
                    end[2] = start[2];
                } else {
                    end[0] = start[0];
                }
                placement.end = Some(end);
                if tool == Tool::Wall {
                    doc.wall_segment_candidate(start, end)
                } else {
                    let shape = if let Tool::ArchedPassage(shape) = tool {
                        shape
                    } else {
                        OpeningShape::Rectangle
                    };
                    tunnel_candidate(doc, start, end, shape)
                }
            }
            Tool::Doorway | Tool::ArchedOpening(_) | Tool::Door => {
                placement.wall_candidate(doc, &self.viewport, point, step)
            }
            Tool::Light => {
                placement.light_candidate(doc, &self.viewport, &self.catalog, point, at, step)
            }
            Tool::WallSign => self.sign_placement(point),
            Tool::HordeSpawn {
                wall,
                opening,
                spawn,
            } => doc
                .horde_spawn_candidate(wall, opening, spawn, at)
                .map(|raw| (raw, ObjectId::Wall(wall))),
            Tool::ElectricalPanel => super::electrical_panel::candidate(
                doc,
                &self.viewport,
                &mut placement.wall_picking,
                point,
                step,
            ),
        };
        match result {
            Ok((raw, id)) => {
                if self
                    .placement
                    .as_ref()
                    .and_then(|p| p.candidate.as_ref())
                    .is_some_and(|(previous, _)| previous == &raw)
                {
                    return;
                }
                let checked = self
                    .check_focused_edit(&raw)
                    .and_then(|()| doc.validate_candidate(&raw));
                match checked {
                    Ok(level) => {
                        if tool.is_horde_spawn() {
                            self.viewport.update_horde_guides(&level);
                        } else {
                            self.viewport.rebuild_draft(&level);
                        }
                        if let Some(p) = &mut self.placement {
                            p.candidate = Some((raw, id));
                        }
                        self.status = placement_preview_message(tool, start_point, at, &level, id);
                    }
                    Err(e) => self.placement_error(&e),
                }
            }
            Err(e) => self.placement_error(&e),
        }
    }
    fn placement_error(&mut self, error: &str) {
        // Remove the last valid ghost when the next point is invalid.
        if let Some(placement) = &mut self.placement
            && placement.candidate.take().is_some()
            && let Some(doc) = &self.document
        {
            if placement.tool.is_horde_spawn() {
                self.viewport.update_horde_guides(doc.level());
            } else {
                self.viewport.rebuild(doc.level());
            }
        }
        self.status = format!("{error}. Esc cancels.");
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Viewport tools consume pointer, Escape and focus-loss events; other SDL metadata is unrelated."
    )]
    pub(super) fn construction_event(&mut self, event: &Event, window: &Window) -> bool {
        let size = window.size_in_pixels();
        let convert = |x, y| {
            super::layout::window_to_ui(DrawableSize::new(size.0, size.1), window.size(), [x, y])
        };
        if self.placement.is_some() {
            return self.placement_event(event, window);
        }
        if self.wall_drag.is_some() {
            match event {
                Event::KeyDown {
                    keycode: Some(Keycode::Escape),
                    ..
                }
                | Event::Window {
                    win_event: WindowEvent::FocusLost,
                    ..
                } => {
                    self.cancel_placement();
                    self.status = "Wall drag cancelled.".into();
                }
                Event::MouseMotion { x, y, .. }
                | Event::MouseButtonUp {
                    mouse_btn: MouseButton::Left,
                    x,
                    y,
                    ..
                } => {
                    if let Some(p) = convert(*x, *y) {
                        self.update_wall_drag(p);
                    }
                    if matches!(event, Event::MouseButtonUp { .. })
                        && let Some(drag) = self.wall_drag.take()
                    {
                        if let Some(raw) = drag.candidate {
                            let result = self
                                .document
                                .as_mut()
                                .ok_or_else(|| "No project".to_string())
                                .and_then(|d| {
                                    let expected = d.raw().clone();
                                    d.apply_authoring_edit(&expected, raw)
                                });
                            self.report(result);
                        }
                        self.changed();
                    }
                }
                _ => {}
            }
            return true;
        }
        if self.popup.is_none()
            && self.viewport.editing_scene_ready()
            && let Event::MouseButtonDown {
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            } = event
            && let Some(p) = convert(*x, *y).filter(|p| self.viewport.contains_ui(*p))
        {
            return self.begin_wall_drag(p);
        }
        false
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Placement owns only pointer, Escape and focus-loss events."
    )]
    fn placement_event(&mut self, event: &Event, window: &Window) -> bool {
        let size = window.size_in_pixels();
        let convert = |x, y| {
            super::layout::window_to_ui(DrawableSize::new(size.0, size.1), window.size(), [x, y])
        };
        match event {
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                ..
            }
            | Event::Window {
                win_event: WindowEvent::FocusLost,
                ..
            } => {
                self.discard_placement();
            }
            Event::MouseMotion { x, y, .. } => {
                if let Some(p) = convert(*x, *y).filter(|p| self.viewport.contains_ui(*p)) {
                    self.update_placement(p);
                }
            }
            Event::MouseButtonUp {
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            } => {
                if let Some(point) = convert(*x, *y).filter(|p| self.viewport.contains_ui(*p)) {
                    let Some(at) = self.placement_position(point) else {
                        return true;
                    };
                    if self.begin_placement_point(at) {
                        return true;
                    }
                    self.update_placement(point);
                    if let Some(p) = &mut self.placement
                        && p.tool == Tool::RailPath
                    {
                        if p.candidate.is_some()
                            && let Some(end) = p.end
                        {
                            p.points.push(end);
                            self.status = "Draft point added. Continue or Apply path; Esc discards the whole draft.".into();
                        }
                        return true;
                    }
                    let Some((raw, id)) = self.placement.as_mut().and_then(|p| p.candidate.take())
                    else {
                        return true;
                    };
                    let result = self
                        .document
                        .as_mut()
                        .ok_or_else(|| "No project".to_string())
                        .and_then(|d| {
                            let expected = d.raw().clone();
                            d.apply_authoring_edit(&expected, raw)
                        });
                    if result.is_ok() {
                        self.selected = Some(id);
                        let chain = self
                            .placement
                            .as_ref()
                            .is_some_and(|p| p.chain && p.tool == Tool::Wall);
                        if chain {
                            if let Some(p) = &mut self.placement {
                                p.start = p.end;
                            }
                        } else {
                            self.placement = None;
                        }
                        let sign = matches!(id, ObjectId::Decal(_));
                        self.changed();
                        if sign {
                            self.popup = Some(super::actions::Popup::WallSigns);
                        }
                        self.status = if chain {
                            "Wall placed. Click the next endpoint; Esc finishes the chain."
                        } else {
                            "Placed. Use Add again to repeat; Ctrl Z undoes this action."
                        }
                        .into();
                    }
                    self.report(result);
                    return true;
                }
                return false;
            }
            Event::MouseButtonDown {
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            } => return convert(*x, *y).is_some_and(|p| self.viewport.contains_ui(p)),
            _ => return false,
        }
        true
    }
    fn begin_placement_point(&mut self, at: [f32; 3]) -> bool {
        if let Some(p) = &mut self.placement
            && p.tool.takes_endpoints()
            && p.start.is_none()
        {
            p.start = Some(at);
            self.status = if p.tool == Tool::RailPath {
                "Draft start set. Click to add the next point; Esc discards the draft."
            } else {
                "Start set. Move the pointer, then click the endpoint. Esc cancels."
            }
            .into();
            return true;
        }
        false
    }
    pub(super) fn apply_path_placement(&mut self) -> Result<(), String> {
        let p = self
            .placement
            .as_ref()
            .ok_or("Start a railing path first")?;
        if p.tool != Tool::RailPath || p.points.is_empty() {
            return Err("Click at least one valid endpoint before Apply path".into());
        }
        let start = p.start.ok_or("Choose a path start")?;
        let end = *p.points.last().ok_or("Choose a path endpoint")?;
        let previous = p
            .points
            .get(..p.points.len().saturating_sub(1))
            .unwrap_or_default();
        let doc = self.document.as_ref().ok_or("Open a project")?;
        let (raw, _) = super::railings::candidate(doc, start, previous, end)?;
        self.check_focused_edit(&raw)?;
        let expected = doc.raw().clone();
        self.document
            .as_mut()
            .ok_or("Open a project")?
            .apply_authoring_edit(&expected, raw)?;
        self.cancel_placement();
        self.status = "Railing placed. One Undo removes the entire path.".into();
        Ok(())
    }
    fn begin_wall_drag(&mut self, point: [f32; 2]) -> bool {
        let Some(id @ ObjectId::Wall(i)) = self.selected else {
            return false;
        };
        if !self.editable(id) {
            self.status = "Wall is locked. Unlock it in Layers before editing.".into();
            return false;
        }
        let Some(doc) = &self.document else {
            return false;
        };
        let Some(wall) = doc.level().walls.get(i) else {
            return false;
        };
        let endpoint = super::document::wall_edit::endpoints(wall)
            .into_iter()
            .enumerate()
            .find_map(|(endpoint_index, p)| {
                let projected = self.viewport.project(Vec3::from_array(p))?;
                ((projected[0] - point[0]).hypot(projected[1] - point[1]) < 6.0)
                    .then_some(endpoint_index == 1)
            });
        if endpoint.is_none() && self.viewport.pick(point) != Some(id) {
            return false;
        }
        let Some(anchor) = floor_point(self, point, wall.y) else {
            return false;
        };
        let Ok(original) = doc.transform(id) else {
            return false;
        };
        self.wall_drag = Some(WallDrag {
            id,
            original,
            candidate: None,
            anchor,
            endpoint,
        });
        self.status = if endpoint.is_some() {
            "Drag endpoint to change wall length; Esc cancels."
        } else {
            "Drag wall across the floor; attachments follow. Esc cancels."
        }
        .into();
        true
    }
    fn update_wall_drag(&mut self, point: [f32; 2]) {
        let Some(drag) = &self.wall_drag else {
            return;
        };
        let Some(at) = floor_point(self, point, drag.original.position[1]) else {
            return;
        };
        let mut pose = drag.original;
        let snap = |v: f32| {
            if self.view.snap {
                (v / self.step).round() * self.step
            } else {
                v
            }
        };
        if let Some(end) = drag.endpoint {
            let axis = if pose.size[0] >= pose.size[2] { 0 } else { 2 };
            let delta = snap(
                at.get(axis).copied().unwrap_or(0.0)
                    - drag.anchor.get(axis).copied().unwrap_or(0.0),
            );
            if end {
                if let Some(length) = pose.size.get_mut(axis) {
                    *length += delta;
                }
            } else {
                if let Some(origin) = pose.position.get_mut(axis) {
                    *origin += delta;
                }
                if let Some(length) = pose.size.get_mut(axis) {
                    *length -= delta;
                }
            }
        } else {
            pose.position[0] += snap(at[0] - drag.anchor[0]);
            pose.position[2] += snap(at[2] - drag.anchor[2]);
            if self.view.snap
                && let Some(doc) = &self.document
            {
                pose = super::document::wall_edit::snap_wall_pose_to_floor_edge(
                    doc.level(),
                    pose,
                    self.step,
                );
            }
        }
        if let (Some(end), Some(doc), ObjectId::Wall(index)) =
            (drag.endpoint, &self.document, drag.id)
            && self.view.snap
        {
            pose = super::document::wall_edit::snap_wall_endpoint_to_neighbour(
                doc.level(),
                index,
                pose,
                end,
                self.step.max(0.2) * 0.75,
            );
        }
        let ObjectId::Wall(index) = drag.id else {
            return;
        };
        let result = self
            .document
            .as_ref()
            .ok_or_else(|| "No project".to_string())
            .and_then(|d| d.wall_edit_preview(index, pose))
            .and_then(|(raw, level)| {
                self.check_focused_edit(&raw)?;
                Ok((raw, level))
            });
        match result {
            Ok((raw, level)) => {
                self.viewport.rebuild_draft(&level);
                if let Some(d) = &mut self.wall_drag {
                    d.candidate = Some(raw);
                }
                self.status = format!(
                    "Wall {:.2}m | release applies once | Esc cancels",
                    pose.size[0].max(pose.size[2])
                );
            }
            Err(e) => {
                if let Some(d) = &mut self.wall_drag {
                    d.candidate = None;
                }
                if let Some(doc) = &self.document {
                    self.viewport.rebuild(doc.level());
                }
                self.status = e;
            }
        }
    }
}
pub(super) fn draw(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    if let Some(p) = &app.placement {
        ui::rect(v, [110.0, 34.0, 258.0, 29.0], [0.06, 0.13, 0.17, 1.0]);
        ui::text(v, p.hint(), 114.0, 36.0, ui::INK, 62);
        if p.tool == Tool::Wall {
            ui::button(
                v,
                hits,
                [114.0, 48.0, 87.0, 12.0],
                if p.chain { "Chain: On" } else { "Chain: Off" },
                Action::ChainWalls,
                true,
            );
        }
        if p.tool == Tool::RailPath {
            ui::button(
                v,
                hits,
                [114.0, 48.0, 87.0, 12.0],
                "Apply path",
                Action::ApplyPlacement,
                !p.points.is_empty(),
            );
        }
        ui::button(
            v,
            hits,
            [308.0, 48.0, 56.0, 12.0],
            if p.tool == Tool::RailPath {
                "Discard"
            } else {
                "Cancel / Esc"
            },
            Action::CancelPlacement,
            true,
        );
    }
}

fn placement_preview_message(
    tool: Tool,
    start: Option<[f32; 3]>,
    point: [f32; 3],
    level: &crate::engine::level::LevelDef,
    id: ObjectId,
) -> String {
    match tool {
        Tool::Wall => format!(
            "Wall {:.2}m | click to place | Esc cancels",
            start.map_or(0.0, |s| (s[0] - point[0]).hypot(s[2] - point[2]))
        ),
        Tool::RailPath => {
            "Click to add a draft point. Apply path places it; Esc discards the draft.".into()
        }
        Tool::ElectricalPanel => super::electrical_panel::preview_message(level, id).into(),
        Tool::HordeSpawn {
            wall: _,
            opening: _,
            spawn: _,
        } => "Linked spawn preview. Click to place; Esc cancels.".into(),
        Tool::Door
        | Tool::Doorway
        | Tool::ArchedOpening(_)
        | Tool::Tunnel
        | Tool::ArchedPassage(_)
        | Tool::Light
        | Tool::WallSign => "Preview ready. Click to place; Esc cancels.".into(),
    }
}

fn tunnel_candidate(
    doc: &super::Document,
    start: [f32; 3],
    end: [f32; 3],
    shape: OpeningShape,
) -> Result<(serde_json::Value, ObjectId), String> {
    let (index, room) = doc
        .level()
        .rooms
        .iter()
        .enumerate()
        .find(|(_, r)| {
            [start, end].iter().all(|p| {
                p[0] >= r.x
                    && p[0] <= r.x + r.width
                    && p[2] >= r.z
                    && p[2] <= r.z + r.depth
                    && (r.floor_y - p[1]).abs() < 0.05
            })
        })
        .ok_or("Both mouths must be on one room floor")?;
    let mut raw = doc.raw().clone();
    let parent = raw
        .get_mut("rooms")
        .and_then(|v| v.get_mut(index))
        .ok_or("Missing carrier")?;
    let tunnels = super::document::record_array_mut(parent, "tunnels")?;
    let (width, clearance): (f32, f32) = if shape.is_arch() {
        (2.4, 2.35)
    } else {
        (1.1, 1.05)
    };
    let tunnel = crate::engine::level::construction::TunnelDef {
        start: [start[0] - room.x, start[2] - room.z],
        end: [end[0] - room.x, end[2] - room.z],
        width,
        clearance,
        thickness: 0.1,
        shape,
        material: None,
    };
    tunnels.push(serde_json::to_value(tunnel).map_err(|error| error.to_string())?);
    drop(doc.validate_candidate(&raw)?);
    Ok((raw, ObjectId::Room(index)))
}
fn light_candidate(
    doc: &super::Document,
    at: [f32; 3],
) -> Result<(serde_json::Value, ObjectId), String> {
    let mut raw = doc.raw().clone();
    let ceiling_room = doc.level().rooms.iter().find(|room| {
        let (left, right, front, back) = room.bounds();
        at[0] >= left
            && at[0] <= right
            && at[2] >= front
            && at[2] <= back
            && (room.floor_y - at[1]).abs() < 0.05
    });
    ceiling_room
        .ok_or_else(|| "Place the light inside the selected room floor".to_string())
        .and_then(|room| {
            let id =
                super::document::objects::add(&mut raw, doc.level(), ObjectKind::Light, at, None)?;
            let record = super::document::objects::object_mut(&mut raw, id)?;
            drop(record.insert(
                "y".into(),
                serde_json::json!(room.ceiling_y_at(at[0], at[2])),
            ));
            let _validated = doc.validate_candidate(&raw)?;
            Ok((raw, id))
        })
}
