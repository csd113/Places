//! Direct viewport tools: previews are private; each click commits one edit.
mod wall_drag;
use crate::editor::{
    App,
    document::{
        EditRevision, ObjectId, PreparedEdit, Transform,
        mounting::FixturePlacement,
        wall_edit::{
            DoorwayPlacement, DoorwayTarget, segment,
            snap::{self, Snap},
        },
    },
    ui::{self, Action, Hit, Paint},
};
use crate::engine::{
    level::{DoorKind, LevelDef, LevelSurfaces, LightMount, OpeningShape},
    render::DrawableSize,
};
use glam::Vec3;
use sdl3::{
    event::{Event, WindowEvent},
    keyboard::Keycode,
    mouse::MouseButton,
    video::Window,
};
pub(in crate::editor) use wall_drag::WallDrag;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Tool {
    Tunnel,
    RailPath,
    Wall,
    Doorway,
    ArchedOpening(OpeningShape),
    ArchedPassage(OpeningShape),
    Door,
    Prop,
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
            Self::Wall => "Click start and end. Hold Shift to release snaps.",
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
            Self::Light => "Click a floor to fit a ceiling light. Esc cancels.",
            Self::Prop => "Point at a floor to preview. Click to place. Esc cancels.",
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
pub(in crate::editor) enum PlacementAsset {
    Fixture(FixturePlacement),
    Switch {
        bounds: crate::engine::spatial::Aabb,
        assign: bool,
    },
    Prop {
        model: String,
        bounds: crate::engine::spatial::Aabb,
    },
    DoorStyle(DoorKind),
}

pub(in crate::editor) struct Placement {
    points: Vec<[f32; 3]>,
    // A movable endpoint is a proposal. Apply always uses the last clicked path.
    confirmed_path: Option<Box<PreparedEdit>>,
    prior_focus: Option<crate::editor::focus::Focus>,
    pub tool: Tool,
    asset: Option<PlacementAsset>,
    start: Option<[f32; 3]>,
    base: EditRevision,
    candidate: Option<(Box<PreparedEdit>, ObjectId)>,
    pub chain: bool,
    wall_picking: Option<crate::editor::viewport::WallPicking>,
    wall_snap: Snap,
    release_snap: bool,
    cursor: Option<[f32; 2]>,
    end: Option<[f32; 3]>,
}
impl Placement {
    pub(in crate::editor) fn checkpoint(&self) -> serde_json::Value {
        serde_json::json!({"tool":format!("{:?}",self.tool),"start":self.start,"end":self.end,"candidate":self.candidate.is_some() || self.confirmed_path.is_some(),"chain":self.chain,"snap":self.wall_snap.label()})
    }

    fn source_picking(
        &mut self,
        viewport: &crate::editor::viewport::Viewport,
    ) -> Option<&crate::editor::viewport::WallPicking> {
        if self.wall_picking.is_none() {
            self.wall_picking = viewport.wall_picking();
        }
        self.wall_picking.as_ref()
    }

    fn visible_floor_point(
        &mut self,
        viewport: &crate::editor::viewport::Viewport,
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
        viewport: &crate::editor::viewport::Viewport,
        point: [f32; 2],
    ) -> Option<Result<[f32; 3], &'static str>> {
        if self.tool.is_horde_spawn() {
            return Some(
                viewport
                    .pick_walkable_floor(point)
                    .map(|hit| hit.to_array()),
            );
        }
        if matches!(
            &self.asset,
            Some(PlacementAsset::Prop {
                model: _,
                bounds: _
            })
        ) || matches!(&self.asset, Some(PlacementAsset::Fixture(fixture)) if fixture.mount == LightMount::Ceiling)
        {
            return Some(self.visible_floor_point(viewport, point));
        }
        None
    }

    fn wall_target(
        &mut self,
        doc: &crate::editor::Document,
        viewport: &crate::editor::viewport::Viewport,
        point: [f32; 2],
    ) -> Result<(ObjectId, DoorwayTarget, (Vec3, Vec3)), String> {
        // Keep hover and release on the authoritative scene even after the
        // candidate has added a cutout or installed its own door leaf.
        let picking = self
            .source_picking(viewport)
            .ok_or("Wait for the current scene preview")?;
        let ray = viewport.ray(point).ok_or("Point at a visible wall")?;
        let (id, target) = picking.surface_target(doc.level(), ray)?;
        Ok((id, target, ray))
    }

    fn wall_candidate(
        &mut self,
        doc: &crate::editor::Document,
        viewport: &crate::editor::viewport::Viewport,
        point: [f32; 2],
        step: Option<f32>,
    ) -> Result<(serde_json::Value, ObjectId), String> {
        let (ObjectId::Wall(index), target, _) = self.wall_target(doc, viewport, point)? else {
            return Err("Doorways and openings require a rectangular wall.".into());
        };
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

    fn switch_candidate(
        &mut self,
        doc: &crate::editor::Document,
        viewport: &crate::editor::viewport::Viewport,
        point: [f32; 2],
        step: Option<f32>,
        catalog: &crate::engine::assets::AssetCatalog,
    ) -> Result<(serde_json::Value, ObjectId), String> {
        let (index, target, ray) = self.wall_target(doc, viewport, point)?;
        if !matches!(target, DoorwayTarget::WallFace(_)) {
            return Err("The switch needs a solid wall clear of openings.".into());
        }
        let Some(PlacementAsset::Switch { bounds, assign: _ }) = &self.asset else {
            return Err("Choose a wall switch first.".into());
        };
        doc.switch_candidate(index, ray, *bounds, step, catalog)
    }

    fn light_candidate(
        &mut self,
        doc: &crate::editor::Document,
        viewport: &crate::editor::viewport::Viewport,
        catalog: &crate::engine::assets::AssetCatalog,
        point: [f32; 2],
        at: [f32; 3],
        step: Option<f32>,
    ) -> Result<(serde_json::Value, ObjectId), String> {
        let Some(PlacementAsset::Fixture(fixture)) = &self.asset else {
            return Err("Choose a fixture first".into());
        };
        if catalog
            .get(&fixture.id)
            .is_none_or(|entry| !entry.is_light())
        {
            return Err("The chosen fixture is no longer in the catalog".into());
        }
        if fixture.mount == LightMount::Ceiling {
            return fixture.ceiling(doc, at, step, catalog);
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
        if matches!(
            self.asset,
            Some(PlacementAsset::Switch {
                bounds: _,
                assign: _
            })
        ) {
            return "Click a solid wall face to mount the switch. Esc cancels.";
        }
        self.tool.hint()
    }
}
pub(in crate::editor) fn floor_point(app: &App, point: [f32; 2], height: f32) -> Option<[f32; 3]> {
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
    pub(in crate::editor) fn start_switch_placement(&mut self, assign: bool) -> Result<(), String> {
        let doc = self.document.as_ref().ok_or("Open a project first.")?;
        if doc.level().walls.is_empty() && doc.level().wall_segments.is_empty() {
            return Err("Add a wall before mounting a switch.".into());
        }
        let bounds = crate::editor::document::mounting::prop_bounds(
            crate::editor::tools::lighting::WALL_SWITCH,
            &self.catalog,
            |path| self.viewport.placement_model(path),
        )?;
        self.begin_placement(Tool::Prop, Some(PlacementAsset::Switch { bounds, assign }))
    }

    pub(in crate::editor) fn start_prop_placement(&mut self, id: &str) -> Result<(), String> {
        if id == crate::editor::tools::lighting::WALL_SWITCH {
            return self.start_switch_placement(false);
        }
        if self.document.is_none() {
            return Err("Open a project first".into());
        }
        let bounds = crate::editor::document::mounting::prop_bounds(id, &self.catalog, |path| {
            self.viewport.placement_model(path)
        })?;
        self.begin_placement(
            Tool::Prop,
            Some(PlacementAsset::Prop {
                model: id.to_owned(),
                bounds,
            }),
        )
    }

    pub(in crate::editor) fn start_placement(&mut self, tool: Tool) -> Result<(), String> {
        if tool == Tool::Prop {
            return Err("Choose a prop in the asset catalog first.".into());
        }
        let asset = if tool == Tool::Light {
            Some(PlacementAsset::Fixture(FixturePlacement::new(
                crate::editor::document::DEFAULT_FIXTURE.into(),
                &self.catalog,
                |path| self.viewport.placement_model(path),
            )?))
        } else {
            None
        };
        self.begin_placement(tool, asset)
    }

    pub(in crate::editor) fn start_asset_placement(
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
        }
        let base = document.revision();
        self.cancel_placement();
        if let Some(doc) = &mut self.document {
            if let Some(PlacementAsset::Switch { bounds, assign: _ }) = &asset {
                doc.remember_wall_model(crate::editor::tools::lighting::WALL_SWITCH, *bounds);
            } else if let Some(PlacementAsset::Fixture(fixture)) = &asset
                && fixture.mount == LightMount::Wall
            {
                doc.remember_wall_model(&fixture.id, fixture.bounds);
            }
        }
        let prior = self.focus.clone();
        self.popup = None;
        self.focus.isolated = None;
        // Support picking requires the floor or wall and the new object's layer.
        self.focus.hidden[0] = false;
        if tool == Tool::Light {
            self.focus.hidden[2] = false;
        } else if tool == Tool::Prop {
            self.focus.hidden[1] = false;
        } else if tool.is_horde_spawn() {
            self.focus.hidden[3] = false;
        }
        let prior_focus = (prior != self.focus).then_some(prior);
        if prior_focus.is_some()
            && let Some(doc) = &mut self.document
        {
            doc.remember_focus(&self.focus);
            self.viewport.set_focus(self.focus.clone());
            self.viewport.rebuild(doc.level());
        }
        let placement = Placement {
            base,
            points: Vec::new(),
            confirmed_path: None,
            prior_focus,
            tool,
            asset,
            start: None,
            candidate: None,
            chain: false,
            wall_picking: None,
            wall_snap: Snap::Free,
            release_snap: false,
            cursor: None,
            end: None,
        };
        self.status = placement.hint().into();
        self.placement = Some(placement);
        Ok(())
    }
    pub(in crate::editor) fn retire_construction(&mut self) {
        let placement = self.placement.take();
        if self.escalator.take().is_some() || placement.is_some() || self.wall_drag.is_some() {
            self.viewport.highlight(None, &[]);
        }
        if let Some(active) = placement
            && let Some(prior) = active.prior_focus
            && let Some(doc) = &mut self.document
            && doc.revision() == active.base
        {
            self.focus = prior;
            doc.remember_focus(&self.focus);
            self.viewport.set_focus(self.focus.clone());
        }
        self.wall_drag = None;
    }

    pub(in crate::editor) fn cancel_placement(&mut self) {
        let restore = self.placement.as_ref().is_some_and(|placement| {
            placement.candidate.is_some()
                || placement.confirmed_path.is_some()
                || placement.prior_focus.is_some()
        }) || self
            .wall_drag
            .as_ref()
            .is_some_and(|drag| drag.candidate.is_some())
            || self.escalator.is_some();
        self.retire_construction();
        if restore && let Some(doc) = &self.document {
            self.viewport.rebuild(doc.level());
            self.viewport.select(self.selected);
        }
    }
    pub(in crate::editor) fn discard_placement(&mut self) {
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

    pub(in crate::editor) fn placement_floor(&self) -> f32 {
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
                    ObjectId::WallSegment(i) => doc.level().wall_segments.get(i).map(|w| w.y),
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
                self.placement_error(crate::editor::tools::railings::FOOTING_CUE);
            }
            return picked;
        }
        if let Some(picked) = self
            .placement
            .as_mut()
            .and_then(|placement| placement.pick_visible_floor(&self.viewport, point))
        {
            return match picked {
                Ok(mut hit) => {
                    if self.view.snap
                        && self
                            .placement
                            .as_ref()
                            .is_some_and(|placement| placement.tool == Tool::Prop)
                    {
                        hit[0] = (hit[0] / self.step).round() * self.step;
                        hit[2] = (hit[2] / self.step).round() * self.step;
                    }
                    Some(hit)
                }
                Err(error) => {
                    self.placement_error(error);
                    None
                }
            };
        }
        if self.placement.as_ref().is_some_and(|p| {
            matches!(&p.asset, Some(PlacementAsset::Switch{ bounds:_, assign:_ })) || matches!(&p.asset, Some(PlacementAsset::Fixture(fixture)) if fixture.mount == LightMount::Wall) || matches!(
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
        let Some(mut at) = floor_point(self, point, floor) else {
            self.placement_error("Point at the active floor");
            return None;
        };
        if let Some(placement) = self.placement.as_mut().filter(|p| p.tool == Tool::Wall) {
            placement.cursor = Some(point);
            let anchor = placement.start.map(|[x, _, z]| glam::Vec2::new(x, z));
            let grid = (self.view.snap && !placement.release_snap).then_some(self.step);
            let (snapped, kind) = snap::point(doc.level(), at, anchor, None, grid);
            placement.wall_snap = kind;
            return Some(snapped);
        }
        if self.view.snap {
            at[0] = (at[0] / self.step).round() * self.step;
            at[2] = (at[2] / self.step).round() * self.step;
            let mut nearest = None;
            for wall in &doc.level().walls {
                if (wall.y - floor).abs() > 0.05 {
                    continue;
                }
                for end in crate::editor::document::wall_edit::endpoints(wall) {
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

    fn update_placement(&mut self, point: [f32; 2], at: [f32; 3]) {
        let (Some(placement), Some(doc)) = (&mut self.placement, &self.document) else {
            return;
        };
        if placement.base != doc.revision() {
            self.placement_error("The source changed. Restart this placement.");
            return;
        }
        let (tool, start_point) = (placement.tool, placement.start);
        if tool.takes_endpoints() && start_point.is_none() {
            if tool == Tool::Wall {
                let label = placement.wall_snap.label();
                self.status = format!(
                    "{label}  /  Start X {:.2}  Z {:.2}  /  Y {:.2} m",
                    at[0], at[2], at[1]
                );
            }
            let marker = marker_bounds(Vec3::from_array(at), 0.10);
            self.viewport
                .highlight_placement(Some(Vec3::from_array(at)), Some(marker), &[]);
            return;
        }
        let start = start_point.unwrap_or(at);
        let step = self.view.snap.then_some(self.step);
        let result = match tool {
            Tool::RailPath => return self.update_rail_path(start, at),
            Tool::Wall => {
                if placement.end == Some(at) && placement.candidate.is_some() {
                    return;
                }
                placement.end = Some(at);
                doc.wall_segment_candidate(start, at)
            }
            Tool::Tunnel | Tool::ArchedPassage(_) => {
                let mut end = at;
                if (end[0] - start[0]).abs() >= (end[2] - start[2]).abs() {
                    end[2] = start[2];
                } else {
                    end[0] = start[0];
                }
                if placement.end == Some(end) && placement.candidate.is_some() {
                    return;
                }
                placement.end = Some(end);
                let shape = if let Tool::ArchedPassage(shape) = tool {
                    shape
                } else {
                    OpeningShape::Rectangle
                };
                tunnel_candidate(doc, start, end, shape)
            }
            Tool::Doorway | Tool::ArchedOpening(_) | Tool::Door => {
                placement.wall_candidate(doc, &self.viewport, point, step)
            }
            Tool::Prop
                if matches!(
                    &placement.asset,
                    Some(PlacementAsset::Switch {
                        bounds: _,
                        assign: _
                    })
                ) =>
            {
                placement.switch_candidate(doc, &self.viewport, point, step, &self.catalog)
            }
            Tool::Prop => {
                if placement.end == Some(at) && placement.candidate.is_some() {
                    return;
                }
                placement.end = Some(at);
                let Some(PlacementAsset::Prop { model, bounds }) = &placement.asset else {
                    self.placement_error("Choose a catalog prop first");
                    return;
                };
                doc.floor_prop_candidate(model, at, &self.catalog, *bounds)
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
            Tool::ElectricalPanel => crate::editor::tools::electrical_panel::candidate(
                doc,
                &self.viewport,
                &mut placement.wall_picking,
                point,
                step,
            ),
        };
        self.check_placement(result);
    }

    fn check_placement(&mut self, result: Result<(serde_json::Value, ObjectId), String>) {
        let Some(doc) = self.document.as_ref() else {
            return;
        };
        match result {
            Ok((raw, id)) => {
                if self
                    .placement
                    .as_ref()
                    .and_then(|p| p.candidate.as_ref())
                    .is_some_and(|(previous, _)| previous.raw() == &raw)
                {
                    return;
                }
                match doc.prepare_candidate(raw) {
                    Ok(candidate) => self.preview_placement(candidate, id),
                    Err(e) => self.placement_error(&e),
                }
            }
            Err(e) => self.placement_error(&e),
        }
    }
    fn update_rail_path(&mut self, start: [f32; 3], at: [f32; 3]) {
        let (Some(placement), Some(doc)) = (&mut self.placement, &self.document) else {
            return;
        };
        if placement.end == Some(at) && placement.candidate.is_some() {
            return;
        }
        if placement.points.last() == Some(&at) {
            if placement.candidate.take().is_some()
                && let Some(path) = &placement.confirmed_path
            {
                self.viewport.rebuild_draft(path.level());
            }
            self.status = "Move to the next point or Apply path.".into();
            return;
        }
        placement.end = Some(at);
        match crate::editor::tools::railings::candidate(doc, start, &placement.points, at) {
            Ok((candidate, id)) => self.preview_placement(candidate, id),
            Err(error) => self.placement_error(&error),
        }
    }

    fn preview_placement(&mut self, candidate: PreparedEdit, id: ObjectId) {
        let Some(placement) = &mut self.placement else {
            return;
        };
        if placement.tool.is_horde_spawn() {
            self.viewport.update_horde_guides(candidate.level());
        } else {
            self.viewport.rebuild_draft(candidate.level());
        }
        if placement.tool == Tool::Wall {
            show_wall(&mut self.viewport, candidate.level(), id, true);
        }
        self.status =
            placement_preview_message(placement.tool, placement.wall_snap, candidate.level(), id);
        placement.candidate = Some((Box::new(candidate), id));
    }

    fn placement_error(&mut self, error: &str) {
        // Remove the last valid ghost when the next point is invalid.
        self.viewport.highlight(None, &[]);
        if let Some(placement) = &mut self.placement
            && placement.candidate.take().is_some()
            && let Some(doc) = &self.document
        {
            if placement.tool.is_horde_spawn() {
                self.viewport.update_horde_guides(doc.level());
            } else if let Some(path) = &placement.confirmed_path
                && placement.base == doc.revision()
            {
                self.viewport.rebuild_draft(path.level());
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
    pub(in crate::editor) fn construction_event(&mut self, event: &Event, window: &Window) -> bool {
        let size = window.size_in_pixels();
        let convert = |x, y| {
            crate::editor::ui::layout::window_to_ui(
                DrawableSize::new(size.0, size.1),
                window.size(),
                [x, y],
            )
        };
        if self.wall_snap_event(event) {
            return true;
        }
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
                    let Some(p) = convert(*x, *y) else {
                        self.cancel_placement();
                        self.status = "Wall drag cancelled outside the window.".into();
                        return true;
                    };
                    self.update_wall_drag(p);
                    if matches!(event, Event::MouseButtonUp { .. }) {
                        self.finish_wall_drag();
                    }
                }
                _ => {}
            }
            return true;
        }
        if self.popup.is_none()
            && self.viewport.document_scene_ready()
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
            crate::editor::ui::layout::window_to_ui(
                DrawableSize::new(size.0, size.1),
                window.size(),
                [x, y],
            )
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
                if let Some(p) = convert(*x, *y).filter(|p| self.viewport.contains_ui(*p))
                    && let Some(at) = self.placement_position(p)
                {
                    self.update_placement(p, at);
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
                    self.update_placement(point, at);
                    if let Some(p) = &mut self.placement
                        && p.tool == Tool::RailPath
                    {
                        if let (Some(end), Some((candidate, _))) = (p.end, p.candidate.take()) {
                            p.points.push(end);
                            p.confirmed_path = Some(candidate);
                            self.status = "Draft point added. Continue or Apply path; Esc discards the whole draft.".into();
                        }
                        return true;
                    }
                    self.commit_placement();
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
    fn commit_placement(&mut self) {
        let Some((candidate, id)) = self.placement.as_mut().and_then(|p| p.candidate.take()) else {
            return;
        };
        let result = self
            .document
            .as_mut()
            .ok_or_else(|| "No project".to_string())
            .and_then(|d| d.commit_candidate(*candidate));
        if result.is_ok() {
            self.selected = Some(id);
            let chain = self
                .placement
                .as_ref()
                .is_some_and(|p| p.chain && p.tool == Tool::Wall);
            let circuit = self.placement.as_ref().is_some_and(|placement| {
                matches!(
                    &placement.asset,
                    Some(PlacementAsset::Switch {
                        assign: true,
                        bounds: _
                    })
                )
            });
            if chain {
                if let (Some(p), Some(document)) = (&mut self.placement, &self.document) {
                    p.start = p.end;
                    p.base = document.revision();
                    p.prior_focus = None;
                    p.wall_picking = None;
                }
            } else {
                self.placement = None;
            }
            let sign = matches!(id, ObjectId::Decal(_));
            self.changed();
            if sign {
                self.popup = Some(crate::editor::actions::Popup::WallSigns);
            }
            self.status = if chain {
                "Wall placed. Click the next endpoint; Esc finishes the chain."
            } else {
                "Placed. Use Add again to repeat or Undo to remove it."
            }
            .into();
            if circuit {
                self.switch_placed(id);
            }
        } else if let Some(doc) = &self.document {
            self.viewport.rebuild(doc.level());
        }
        self.report(result);
    }

    fn begin_placement_point(&mut self, at: [f32; 3]) -> bool {
        if let Some(p) = &mut self.placement
            && p.tool.takes_endpoints()
            && p.start.is_none()
        {
            p.start = Some(at);
            self.viewport.highlight(None, &[]);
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
    pub(in crate::editor) fn apply_path_placement(&mut self) -> Result<(), String> {
        let p = self
            .placement
            .as_mut()
            .ok_or("Start a railing path first")?;
        let doc = self.document.as_mut().ok_or("Open a project")?;
        if p.base != doc.revision() {
            return Err("The source changed. Restart the path.".into());
        }
        let path = p
            .confirmed_path
            .take()
            .ok_or("Click at least one valid endpoint before Apply path")?;
        if let Err(error) = doc.commit_candidate(*path) {
            self.cancel_placement();
            return Err(error);
        }
        self.retire_construction();
        self.changed();
        self.status = "Railing placed. One Undo removes the entire path.".into();
        Ok(())
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Only temporary snap overrides are handled here."
    )]
    fn wall_snap_event(&mut self, event: &Event) -> bool {
        let release = match event {
            Event::KeyDown {
                keycode: Some(Keycode::LShift | Keycode::RShift),
                repeat: false,
                ..
            } => true,
            Event::KeyUp {
                keycode: Some(Keycode::LShift | Keycode::RShift),
                ..
            } => false,
            _ => return false,
        };
        if let Some(drag) = &mut self.wall_drag {
            drag.release_snap = release;
        } else if let Some(p) = self.placement.as_mut().filter(|p| p.tool == Tool::Wall) {
            p.release_snap = release;
        } else {
            return false;
        }
        self.refresh_wall_cursor();
        true
    }

    pub(in crate::editor) fn refresh_wall_cursor(&mut self) {
        if let Some(drag) = &self.wall_drag {
            self.update_wall_drag(drag.cursor);
        } else if let Some(point) = self
            .placement
            .as_ref()
            .filter(|p| p.tool == Tool::Wall)
            .and_then(|p| p.cursor)
            && let Some(at) = self.placement_position(point)
        {
            self.update_placement(point, at);
        }
    }
}
pub(in crate::editor) fn draw(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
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
            let label = if app.view.snap && !p.release_snap {
                if p.cursor.is_some() {
                    p.wall_snap.label()
                } else {
                    "Snaps on"
                }
            } else {
                "Free"
            };
            ui::button(
                v,
                hits,
                [204.0, 48.0, 100.0, 12.0],
                &format!("Snap: {label}"),
                Action::Snap,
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

fn wall_message(level: &LevelDef, id: ObjectId, snap: Snap, action: &str) -> String {
    let Some((run, _)) = segment::frame(level, id) else {
        return "Choose two wall endpoints".into();
    };
    format!(
        "{}  /  {:.2} m  /  {:.1}°  /  {:.2} m thick  /  {action}",
        snap.label(),
        run.length,
        segment::heading(run),
        run.half_thickness * 2.0
    )
}

fn marker_bounds(point: Vec3, radius: f32) -> crate::engine::spatial::Aabb {
    crate::engine::spatial::Aabb {
        min: point.to_array().map(|v| v - radius),
        max: point.to_array().map(|v| v + radius),
    }
}

pub(in crate::editor) fn show_wall(
    viewport: &mut crate::editor::viewport::Viewport,
    level: &LevelDef,
    id: ObjectId,
    end: bool,
) {
    let Some((run, y)) = segment::frame(level, id) else {
        return;
    };
    let endpoint = if end { run.end } else { run.start };
    let point = Vec3::new(endpoint.x, y + 0.04, endpoint.y);
    let bounds = marker_bounds(point, 0.055);
    let [near_left, far_left, far_right, near_right] = run.corners().map(|v| [v.x, y + 0.04, v.y]);
    viewport.highlight_placement(
        Some(point),
        Some(bounds),
        &[
            [near_left, far_left, far_right],
            [near_left, far_right, near_right],
        ],
    );
}

fn placement_preview_message(
    tool: Tool,
    snap: Snap,
    level: &crate::engine::level::LevelDef,
    id: ObjectId,
) -> String {
    match tool {
        Tool::Wall => wall_message(level, id, snap, "Click to place"),
        Tool::RailPath => {
            "Click to add a draft point. Apply path places it; Esc discards the draft.".into()
        }
        Tool::ElectricalPanel => {
            crate::editor::tools::electrical_panel::preview_message(level, id).into()
        }
        Tool::Prop => {
            if let ObjectId::Prop(index) = id
                && let Some(prop) = level.props.get(index)
            {
                return format!(
                    "{}  /  X {:.2}  Z {:.2}  /  Click to place  /  Esc cancels",
                    prop.model, prop.x, prop.z
                );
            }
            "Click to place. Esc cancels.".into()
        }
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
    doc: &crate::editor::Document,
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
    let tunnels = crate::editor::document::record_array_mut(parent, "tunnels")?;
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
    Ok((raw, ObjectId::Room(index)))
}
