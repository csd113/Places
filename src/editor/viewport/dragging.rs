//! Axis-constrained viewport translation: private previews, one history commit.
use crate::editor::{
    App,
    document::{Document, EditRevision, ObjectHandle, ObjectId, PreparedEdit, Transform},
};
use crate::engine::{assets::AssetCatalog, render::DrawableSize};
use glam::{Vec2, Vec3};
use sdl3::{
    event::{Event, WindowEvent},
    keyboard::Keycode,
    mouse::MouseButton,
    video::Window,
};

pub(in crate::editor) struct Translation {
    id: ObjectId,
    target: ObjectHandle,
    base: EditRevision,
    candidate: Option<Box<PreparedEdit>>,
    original: Transform,
    proposed: Transform,
    axis: usize,
    edge: Option<crate::editor::document::room_resize::Edge>,
    start: Vec2,
    direction: Vec2,
}

impl Translation {
    fn begin(
        doc: &Document,
        id: ObjectId,
        axis: usize,
        edge: Option<crate::editor::document::room_resize::Edge>,
        start: Vec2,
        direction: Vec2,
    ) -> Result<Self, String> {
        let original = doc.transform(id)?;
        Ok(Self {
            id,
            target: doc
                .handle(id)
                .ok_or("The drag target is no longer available.")?,
            base: doc.revision(),
            candidate: None,
            original,
            proposed: original,
            axis,
            edge,
            start,
            direction,
        })
    }

    fn current(&self, doc: &Document) -> bool {
        self.base == doc.revision() && doc.handle(self.id) == Some(self.target)
    }

    fn raw_candidate(
        &self,
        doc: &Document,
        catalog: &AssetCatalog,
    ) -> Result<serde_json::Value, String> {
        let Some(edge) = self.edge else {
            return doc.drag_raw(self.id, self.proposed, catalog);
        };
        let axis = edge.axis();
        let position = |pose: Transform| pose.position.get(axis).copied().unwrap_or_default();
        doc.room_edge_raw(
            self.id,
            edge,
            position(self.proposed) - position(self.original),
        )
    }
}

impl App {
    fn restore_drag(&mut self) {
        if let Some(doc) = &self.document {
            self.viewport.rebuild(doc.level());
            self.viewport.select(self.selected);
        }
    }

    fn cancel_drag(&mut self, reason: &str) {
        if self
            .translation
            .take()
            .is_some_and(|drag| drag.candidate.is_some())
        {
            self.restore_drag();
        }
        self.status = reason.into();
    }

    fn finish_drag(&mut self) {
        let Some(mut drag) = self.translation.take() else {
            return;
        };
        let Some(candidate) = drag.candidate.take() else {
            if drag.proposed == drag.original {
                self.status = "Position unchanged.".into();
            }
            return;
        };
        let result = self
            .document
            .as_mut()
            .filter(|doc| drag.current(doc))
            .ok_or_else(|| "The source changed. Restart the drag.".to_owned())
            .and_then(|doc| doc.commit_candidate(*candidate));
        if let Err(error) = result {
            self.restore_drag();
            self.report(Err(error));
            return;
        }
        self.selected = Some(drag.id);
        self.changed();
        self.status = "Drag applied in one undo step.".into();
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Drag routing consumes only pointer movement, release, cancellation and focus loss; unrelated SDL metadata is irrelevant."
    )]
    pub(in crate::editor) fn drag_event(&mut self, event: &Event, window: &Window) -> bool {
        let size = window.size_in_pixels();
        let ui_point = |x, y| {
            crate::editor::ui::layout::window_to_ui(
                DrawableSize::new(size.0, size.1),
                window.size(),
                [x, y],
            )
            .map(Vec2::from_array)
        };
        if self.translation.is_some() {
            match event {
                Event::KeyDown {
                    keycode: Some(Keycode::Escape),
                    ..
                }
                | Event::Window {
                    win_event: WindowEvent::FocusLost,
                    ..
                } => {
                    self.cancel_drag("Drag cancelled. The source is unchanged.");
                }
                Event::MouseMotion { x, y, .. }
                | Event::MouseButtonUp {
                    mouse_btn: MouseButton::Left,
                    x,
                    y,
                    ..
                } => {
                    if let Some(point) = ui_point(*x, *y) {
                        self.update_drag(point);
                        if matches!(event, Event::MouseButtonUp { .. }) {
                            self.finish_drag();
                        }
                    } else {
                        self.cancel_drag("Drag cancelled outside the window.");
                    }
                }
                _ => {}
            }
            return true;
        }
        if self.popup.is_some() || !self.viewport.document_scene_ready() {
            return false;
        }
        if let Event::MouseButtonDown {
            mouse_btn: MouseButton::Left,
            x,
            y,
            ..
        } = event
        {
            let Some(point) = ui_point(*x, *y) else {
                return false;
            };
            return self.begin_drag(point);
        }
        false
    }
    fn begin_drag(&mut self, point: Vec2) -> bool {
        if self.selected.is_some_and(|id| !self.editable(id)) {
            return false;
        }
        if self.begin_edge_drag(point) {
            return true;
        }
        let Some(id) = self.selected else {
            return false;
        };
        let Some(bounds) = self.viewport.selected_bounds() else {
            return false;
        };
        let centre = Vec3::from_array(bounds.centre());
        let Some(start) = self.viewport.project(centre).map(Vec2::from_array) else {
            return false;
        };
        for (axis, vector) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
            let Some(end) = self
                .viewport
                .project(Vec3::new(
                    centre.x + vector.x,
                    centre.y + vector.y,
                    centre.z + vector.z,
                ))
                .map(Vec2::from_array)
            else {
                continue;
            };
            let direction = Vec2::new(end.x - start.x, end.y - start.y);
            if direction.length_squared() < 9.0 {
                continue;
            }
            let offset = Vec2::new(point.x - start.x, point.y - start.y);
            let fraction = offset.dot(direction) / direction.length_squared();
            let distance = Vec2::new(
                direction.x.mul_add(-fraction, offset.x),
                direction.y.mul_add(-fraction, offset.y),
            )
            .length();
            if (0.15..=1.2).contains(&fraction) && distance < 4.0 {
                let Some(doc) = &self.document else {
                    return false;
                };
                match Translation::begin(doc, id, axis, None, point, direction) {
                    Ok(drag) => {
                        self.translation = Some(drag);
                        self.status =
                            "Drag along this axis. Release to apply or Esc to cancel.".into();
                    }
                    Err(error) => self.status = error,
                }
                return true;
            }
        }
        false
    }
    fn begin_edge_drag(&mut self, point: Vec2) -> bool {
        use crate::editor::document::room_resize::Edge;
        let Some(ObjectId::Room(index)) = self.selected else {
            return false;
        };
        let Some(doc) = &self.document else {
            return false;
        };
        let Some(room) = doc.level().rooms.get(index) else {
            return false;
        };
        for edge in Edge::ALL {
            let handle = edge.handle(room);
            let Some(start) = self
                .viewport
                .project(Vec3::from_array(handle))
                .map(Vec2::from_array)
            else {
                continue;
            };
            if Vec2::new(point.x - start.x, point.y - start.y).length() > 5.0 {
                continue;
            }
            let mut end = handle;
            if let Some(value) = end.get_mut(edge.axis()) {
                *value += 1.0;
            }
            let Some(projected) = self.viewport.project(Vec3::from_array(end)) else {
                continue;
            };
            let direction = Vec2::new(projected[0] - start.x, projected[1] - start.y);
            if direction.length_squared() < 1.0 {
                self.status = "Orbit the camera to expose this edge's drag direction.".into();
                return true;
            }
            match Translation::begin(
                doc,
                ObjectId::Room(index),
                edge.axis(),
                Some(edge),
                point,
                direction,
            ) {
                Ok(drag) => {
                    self.translation = Some(drag);
                    self.status =
                        "Drag the room edge. The opposite edge stays fixed. Esc cancels.".into();
                }
                Err(error) => self.status = error,
            }
            return true;
        }
        false
    }

    fn update_drag(&mut self, point: Vec2) {
        let Some(drag) = &mut self.translation else {
            return;
        };
        let Some(doc) = self.document.as_ref().filter(|doc| drag.current(doc)) else {
            self.cancel_drag("The source changed. Restart the drag.");
            return;
        };
        let offset = Vec2::new(point.x - drag.start.x, point.y - drag.start.y);
        let mut delta =
            (offset.dot(drag.direction) / drag.direction.length_squared()).clamp(-100.0, 100.0);
        if self.view.snap {
            delta = (delta / self.step).round() * self.step;
        }
        let mut proposed = drag.original;
        if let Some(value) = proposed.position.get_mut(drag.axis) {
            *value += delta;
        }
        if drag.proposed == proposed {
            return;
        }
        drag.proposed = proposed;
        let had_preview = drag.candidate.take().is_some();
        if proposed == drag.original {
            if had_preview {
                self.restore_drag();
            }
            self.status = "Original position. Release to keep it.".into();
            return;
        }
        let prepared = drag
            .raw_candidate(doc, &self.catalog)
            .and_then(|raw| doc.prepare_candidate(raw));
        match prepared {
            Ok(candidate) => {
                self.status = if let ObjectId::Room(index) = drag.id
                    && let Some(room) = candidate.level().rooms.get(index)
                {
                    format!(
                        "Room {}  /  {:.2} x {:.2} m  /  {delta:+.2} m  /  Release to apply",
                        index.saturating_add(1),
                        room.width,
                        room.depth
                    )
                } else {
                    format!("Move {delta:+.2} m  /  Release to apply  /  Esc to cancel")
                };
                self.viewport.rebuild_draft(candidate.level());
                drag.candidate = Some(Box::new(candidate));
            }
            Err(error) => {
                if had_preview {
                    self.restore_drag();
                }
                self.status = format!("Cannot move here. {error}");
            }
        }
    }
}
