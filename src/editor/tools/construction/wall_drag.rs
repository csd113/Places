//! Plan gestures use the point under the initial press as an offset. An
//! off-centre press never shifts a wall or its far endpoint by itself.
use super::{App, EditRevision, ObjectId, PreparedEdit, Transform, floor_point};
use crate::editor::{
    Document,
    document::{
        objects,
        wall_edit::{
            self, segment,
            snap::{self, Snap},
        },
    },
};
use crate::engine::level::{LevelDef, WallFrame};
use glam::{Vec2, Vec3};
use serde_json::json;

pub(in crate::editor) struct WallDrag {
    id: ObjectId,
    original: Transform,
    run: WallFrame,
    base: EditRevision,
    last: Option<Vec2>,
    pub(super) candidate: Option<(Box<PreparedEdit>, ObjectId)>,
    anchor: [f32; 3],
    endpoint: Option<bool>,
    pub(super) release_snap: bool,
    pub(super) cursor: [f32; 2],
}

impl WallDrag {
    const fn original_point(&self) -> Vec2 {
        match self.endpoint {
            Some(true) => self.run.end,
            Some(false) => self.run.start,
            None => Vec2::ZERO,
        }
    }

    fn position(&self, level: &LevelDef, at: [f32; 3], step: Option<f32>) -> (Vec2, Snap) {
        let delta = Vec2::new(at[0] - self.anchor[0], at[2] - self.anchor[2]);
        if delta == Vec2::ZERO {
            return (self.original_point(), Snap::Free);
        }
        let Some(end) = self.endpoint else {
            return step.map_or((delta, Snap::Free), |s| {
                (
                    Vec2::new((delta.x / s).round() * s, (delta.y / s).round() * s),
                    Snap::Grid,
                )
            });
        };
        let (fixed, moving) = if end {
            (self.run.start, self.run.end)
        } else {
            (self.run.end, self.run.start)
        };
        let p = Vec2::new(moving.x + delta.x, moving.y + delta.y);
        let ([x, _, z], kind) = snap::point(
            level,
            [p.x, self.original.position[1], p.y],
            Some(fixed),
            Some(self.id),
            step,
        );
        (Vec2::new(x, z), kind)
    }

    fn candidate(
        &self,
        doc: &Document,
        proposed: Vec2,
        step: Option<f32>,
    ) -> Result<(PreparedEdit, ObjectId), String> {
        let Some(end) = self.endpoint else {
            let mut pose = self.original;
            pose.position[0] += proposed.x;
            pose.position[2] += proposed.y;
            if let (Some(spacing), ObjectId::Wall(_)) = (step, self.id) {
                pose = wall_edit::snap_wall_pose_to_floor_edge(doc.level(), pose, spacing);
            }
            return Ok((doc.prepare_transform(self.id, pose)?, self.id));
        };
        // Keep a snapped endpoint exact even at distant world offsets.
        let field = if end { "end" } else { "start" };
        let (raw, id) = if let ObjectId::Wall(index) = self.id {
            let mut record = segment::project_axis(doc, index)?;
            drop(
                record
                    .as_object_mut()
                    .ok_or("Invalid rectangular wall")?
                    .insert(field.into(), json!(proposed.to_array())),
            );
            segment::axis_candidate(doc, index, record)?
        } else {
            let mut raw = doc.raw().clone();
            drop(
                objects::object_mut(&mut raw, self.id)?
                    .insert(field.into(), json!(proposed.to_array())),
            );
            (raw, self.id)
        };
        Ok((doc.prepare_candidate(raw)?, id))
    }
}

impl App {
    pub(super) fn begin_wall_drag(&mut self, point: [f32; 2]) -> bool {
        let Some(id @ (ObjectId::Wall(_) | ObjectId::WallSegment(_))) = self.selected else {
            return false;
        };
        if !self.editable(id) {
            self.status = "Wall is locked. Unlock it in Layers before editing.".into();
            return false;
        }
        let Some(doc) = &self.document else {
            return false;
        };
        let Some((run, y)) = segment::frame(doc.level(), id) else {
            return false;
        };
        let endpoint = [(false, run.start), (true, run.end)]
            .into_iter()
            .filter_map(|(end, p)| {
                let screen = self.viewport.project(Vec3::new(p.x, y + 0.12, p.y))?;
                let d = (screen[0] - point[0]).hypot(screen[1] - point[1]);
                (d < 6.0).then_some((end, d))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(end, _)| end);
        if endpoint.is_none() && self.viewport.pick(point) != Some(id) {
            return false;
        }
        let plane = if endpoint.is_some() { y + 0.12 } else { y };
        let Some(anchor) = floor_point(self, point, plane) else {
            return false;
        };
        let Ok(original) = doc.transform(id) else {
            return false;
        };
        self.wall_drag = Some(WallDrag {
            base: doc.revision(),
            last: Some(match endpoint {
                Some(true) => run.end,
                Some(false) => run.start,
                None => Vec2::ZERO,
            }),
            id,
            original,
            run,
            candidate: None,
            anchor,
            endpoint,
            release_snap: false,
            cursor: point,
        });
        self.status = if endpoint.is_some() {
            "Drag either endpoint. Hold Shift for free movement. Esc cancels."
        } else {
            "Drag wall across the floor. Hold Shift to release snapping. Esc cancels."
        }
        .into();
        true
    }

    pub(super) fn update_wall_drag(&mut self, point: [f32; 2]) {
        let Some(drag) = &self.wall_drag else { return };
        let hit = floor_point(self, point, drag.anchor[1]);
        let Some(doc) = &self.document else { return };
        if drag.base != doc.revision() {
            self.cancel_placement();
            self.status = "The source changed. Restart the wall drag.".into();
            return;
        }
        let step = (self.view.snap && !drag.release_snap).then_some(self.step);
        let Some(active) = self.wall_drag.as_mut() else {
            return;
        };
        active.cursor = point;
        let position = hit.map(|at| active.position(doc.level(), at, step));
        let proposed = position.map(|(coordinate, _)| coordinate);
        if active.last == proposed {
            return;
        }
        active.last = proposed;
        let previous = active.candidate.take();
        if let Some((offset, kind)) = position
            && offset != active.original_point()
        {
            match active.candidate(doc, offset, step) {
                Ok((candidate, id)) => {
                    self.viewport.rebuild_draft(candidate.level());
                    super::show_wall(
                        &mut self.viewport,
                        candidate.level(),
                        id,
                        active.endpoint.unwrap_or(true),
                    );
                    self.status =
                        super::wall_message(candidate.level(), id, kind, "Release to apply");
                    active.candidate = Some((Box::new(candidate), id));
                    return;
                }
                Err(error) => self.status = error,
            }
        } else if hit.is_some() {
            self.status = "Original wall position. Release to keep it.".into();
        } else {
            self.status = "Point at the floor to position the wall.".into();
        }
        self.viewport.highlight(None, &[]);
        if previous.is_some() {
            self.viewport.rebuild(doc.level());
            self.viewport.select(self.selected);
        }
    }

    pub(super) fn finish_wall_drag(&mut self) {
        let Some(drag) = self.wall_drag.take() else {
            return;
        };
        self.viewport.highlight(None, &[]);
        let Some((candidate, id)) = drag.candidate else {
            if drag.last == Some(drag.original_point()) {
                self.status = "Wall unchanged.".into();
            }
            return;
        };
        let result = self
            .document
            .as_mut()
            .ok_or_else(|| "No project".to_string())
            .and_then(|doc| doc.commit_wall(drag.id, id, *candidate));
        if result.is_ok() {
            if self.focus.isolated == Some(drag.id) {
                self.focus.isolated = Some(id);
            }
            self.selected = Some(id);
            self.changed();
            self.status = "Wall edited. Undo restores its placement.".into();
        } else if let Some(doc) = &self.document {
            self.viewport.rebuild(doc.level());
            self.viewport.select(self.selected);
        }
        self.report(result);
    }
}
