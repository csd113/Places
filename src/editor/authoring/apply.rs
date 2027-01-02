//! Admit one reviewed preview, apply or deletion to the document.

use super::{
    Action, App, Command, Detail, Popup, Tool, Value, circulation, creatures, generators,
    route_preview, routes, ui, walls, wiring,
};
use crate::editor::tools;

impl App {
    pub(super) fn checked_authoring_form(&mut self, apply: bool) -> Result<(), String> {
        if let Err(message) = self.apply_authoring_form(apply) {
            self.discard_authoring_preview();
            let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
                return Err(message);
            };
            if let Some(index) = draft.show_issue(message.clone()) {
                self.ui_focus = Some(ui::ControlId::popup(Action::Author(Command::Field(index))));
            }
            return Err(message);
        }
        Ok(())
    }
    pub(super) fn apply_authoring_form(&mut self, apply: bool) -> Result<(), String> {
        let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
            return Ok(());
        };
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        draft.check_target(doc)?;
        let candidate = if apply
            && draft.preview
            && let Some(edit) = draft.prepared.take()
        {
            *edit
        } else {
            routes::check_actor_change(doc.level(), draft, &self.viewport, &self.catalog)?;
            let edit = doc.prepare_candidate(draft.candidate(doc, &self.catalog)?)?;
            crate::engine::project::validate_level_assets(edit.level(), &self.catalog)?;
            draft.check_geometry(doc, edit.level())?;
            draft.circulation = circulation::review(draft.tool, edit.level(), draft.index);
            edit
        };
        let level = candidate.level();
        let wall_id = walls::result_id(doc, draft, level);
        if apply {
            self.viewport
                .set_environment_preview(draft.environment_before);
            let document = self.document.as_mut().ok_or("Open a project first")?;
            if let (Some(source), Some(target)) = (draft.wall, wall_id) {
                document.commit_wall(source, target, candidate)?;
                if self.focus.isolated == Some(source) {
                    self.focus.isolated = Some(target);
                }
                self.viewport.highlight(None, &[]);
            } else {
                document.commit_candidate(candidate)?;
            }
            let circulation = draft.circulation.take();
            if draft.tool == Tool::Room || circulation.is_some() {
                self.viewport.end_room_preview(false);
            }
            if let Some(scene) = wall_id.or_else(|| draft.scene_target()) {
                self.selected = Some(scene);
            } else if draft.tool == Tool::Shaft {
                self.selected = None;
            }
            let previewed = draft.preview;
            let route = draft.tool == Tool::Route;
            self.popup = None;
            let changes = self
                .document
                .as_mut()
                .and_then(crate::editor::Document::take_changes);
            // A non-geometric command can still be returning from a preview.
            // Restore document picking even when no geometry was invalidated.
            if previewed
                && changes.as_ref().is_none_or(|change| !change.preview())
                && let Some(current) = &self.document
            {
                self.viewport.rebuild(current.level());
            }
            if let Some(committed) = &changes {
                self.apply_changes(Some(committed));
                self.status = "Authored record applied. Undo restores the entire edit.".into();
                if let Some(review) = circulation {
                    self.status = format!("Applied. {}", review.status());
                }
            } else {
                self.viewport.select(self.selected);
                self.status = "No changes to apply.".into();
            }
            if previewed && route {
                self.refresh_navigation_guides();
            }
        } else {
            if draft.tool.environment_preview() {
                self.viewport.set_environment_preview(true);
            }
            self.viewport.rebuild_draft(level);
            if let Some(target) = wall_id {
                tools::construction::show_wall(&mut self.viewport, level, target, true);
            } else if let Some(review) = &draft.circulation {
                review.show(&mut self.viewport);
            } else if draft.tool == Tool::Room {
                let room = level.rooms.get(draft.index).ok_or("Missing room preview")?;
                generators::frame_room(&mut self.viewport, room);
            } else if draft.tool == Tool::Route {
                let route = level.routes.get(draft.index).ok_or("Missing actor route")?;
                let path = route_preview(level, &route.id);
                self.viewport
                    .navigation_guides(Vec::new(), &path, None, None);
            }
            draft.preview = true;
            draft.prepared = Some(Box::new(candidate));
            draft.active = None;
            self.status = draft.preview_status();
        }
        Ok(())
    }
    pub(super) fn delete_authoring_record(&mut self) -> Result<(), String> {
        let Some(Popup::AuthoringForm(draft)) = &self.popup else {
            return Ok(());
        };
        if draft.tool == Tool::EmptyWindow {
            return Err("Cancel to discard the empty-window draft".into());
        }
        if draft.tool == Tool::Glazing {
            return Err("Use Remove pane here or delete the opening in Wall opening.".into());
        }
        if matches!(
            draft.tool,
            Tool::Ceiling
                | Tool::LocalFloor
                | Tool::WallTrim
                | Tool::Shaft
                | Tool::Detail(Detail::Door)
        ) {
            return Err("Use scene Delete for a room".into());
        }
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        draft.check_target(doc)?;
        if let Some(id) = draft.scene_target() {
            doc.delete(id)?;
            self.selected = doc.selection();
            if self.focus.isolated == Some(id) {
                self.focus.isolated = None;
            }
            self.popup = None;
            self.changed();
            return Ok(());
        }
        let mut raw = if draft.tool == Tool::Water {
            doc.delete_water_candidate(draft.index)?
        } else if draft.tool == Tool::Connection {
            wiring::candidate(doc, draft.original.as_ref(), None)?
        } else if draft.tool == Tool::Elevator {
            tools::elevators::remove_candidate(doc, draft.index)?
        } else if draft.tool == Tool::Detail(Detail::Effect) {
            doc.delete_effect_candidate(draft.index)?
        } else {
            doc.raw().clone()
        };
        if creatures::native(draft.tool) {
            let prop = raw
                .get_mut("props")
                .and_then(|v| v.get_mut(draft.index))
                .and_then(Value::as_object_mut)
                .ok_or("Missing creature")?;
            drop(prop.remove(creatures::key(draft.tool)));
        } else if draft.tool == Tool::Surround {
            let values = generators::collection_mut(&mut raw, draft.tool, draft.owner)?;
            let opening = values
                .get_mut(draft.index)
                .and_then(Value::as_object_mut)
                .ok_or("Opening no longer exists")?;
            drop(opening.remove("surround"));
        } else if draft.tool.singleton() {
            drop(
                raw.as_object_mut()
                    .ok_or("Invalid level")?
                    .remove(draft.tool.collection()),
            );
        } else if !matches!(
            draft.tool,
            Tool::Water | Tool::Elevator | Tool::Connection | Tool::Detail(Detail::Effect)
        ) {
            let values = generators::collection_mut(&mut raw, draft.tool, draft.owner)?;
            if draft.index >= values.len() {
                return Err("No saved record to delete".into());
            }
            let removed = values.remove(draft.index);
            if matches!(draft.tool, Tool::Recess | Tool::Detail(Detail::Opening)) {
                crate::editor::document::zombie_horde::unlink_window(&mut raw, &removed);
            }
        }
        let candidate = doc.prepare_candidate(raw)?;
        if matches!(draft.tool, Tool::Deck | Tool::Detail(Detail::VoidBox)) {
            tools::railings::preserve_support(doc.level(), candidate.level())?;
        }
        doc.commit_candidate(candidate)?;
        self.popup = None;
        self.changed();
        Ok(())
    }
}
