//! Surface fitting stays a preview until the author commits the measured pose.
use crate::editor::{
    App,
    actions::Popup,
    document::{self, ObjectHandle, ObjectId, PreparedEdit, mounting::Target},
    ui::{self, Action, Hit, Paint},
};

pub(in crate::editor) struct Draft {
    target: Target,
    owner: ObjectHandle,
    bounds: crate::engine::spatial::Aabb,
    options: &'static [Target],
    prepared: Result<PreparedEdit, String>,
}

impl App {
    pub(in crate::editor) fn start_mount(&mut self) -> Result<(), String> {
        let id = self.selected.ok_or("Choose a prop, fixture or sign.")?;
        let doc = self.document.as_mut().ok_or("Open a project first.")?;
        if matches!(id, ObjectId::Decal(_)) {
            doc.mount_to_surface(id, self.view.snap.then_some(self.step))?;
            self.changed();
            self.status = "Sign fitted. Undo restores its prior position.".into();
            return Ok(());
        }
        let target = document::mounting::Target::for_object(doc.level(), id)?
            .first()
            .copied()
            .ok_or("This object has no supported carrier.")?;
        self.preview_mount(target)
    }

    pub(in crate::editor) fn preview_mount(&mut self, target: Target) -> Result<(), String> {
        let id = self.selected.ok_or("Select a model before fitting it.")?;
        let doc = self.document.as_ref().ok_or("Open a project first.")?;
        let owner = doc.handle(id).ok_or("The selection has changed.")?;
        let options = Target::for_object(doc.level(), id)?;
        let bounds = if let Some(Popup::Mount(draft)) = &self.popup
            && draft.owner == owner
        {
            draft.bounds
        } else {
            document::mounting::measure(doc.level(), id, &self.catalog, |path| {
                self.viewport.placement_model(path)
            })?
        };
        let prepared = document::mounting::fit(
            doc.level(),
            doc.raw(),
            id,
            target,
            self.view.snap.then_some(self.step),
            bounds,
        )
        .and_then(|raw| doc.prepare_candidate(raw));
        match &prepared {
            Ok(edit) => {
                self.viewport.rebuild_draft(edit.level());
                self.status = "Mount preview. Apply to keep this pose or Esc to cancel.".into();
            }
            Err(message) => {
                self.viewport.rebuild(doc.level());
                self.status.clone_from(message);
            }
        }
        self.popup = Some(Popup::Mount(Box::new(Draft {
            target,
            owner,
            bounds,
            options,
            prepared,
        })));
        Ok(())
    }

    pub(in crate::editor) fn apply_mount(&mut self) -> Result<(), String> {
        let Some(Popup::Mount(draft)) = &self.popup else {
            return Err("Choose a mounting surface first.".into());
        };
        let id = self.selected.ok_or("The selection has changed.")?;
        let doc = self.document.as_mut().ok_or("Open a project first.")?;
        if doc.handle(id) != Some(draft.owner) {
            return Err("Selection changed. Preview the mount again.".into());
        }
        if let Err(error) = &draft.prepared {
            return Err(error.clone());
        }
        let Some(Popup::Mount(confirmed)) = self.popup.take() else {
            return Err("The mounting preview expired.".into());
        };
        if let Err(error) = doc.commit_candidate(confirmed.prepared?) {
            self.viewport.rebuild(doc.level());
            return Err(error);
        }
        self.changed();
        self.status = "Mounted. Undo restores the complete previous pose.".into();
        Ok(())
    }
}

pub(in crate::editor) fn draw(draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::rect(v, [299.0, 41.0, 169.0, 160.0], ui::PANEL);
    ui::text(v, "FIT TO SURFACE", 307.0, 50.0, ui::ACCENT, 36);
    for (index, &option) in draft.options.iter().enumerate() {
        let y = f32::from(u16::try_from(index).unwrap_or_default()).mul_add(16.0, 62.0);
        let label = if draft.target == option {
            format!("> {}", option.label())
        } else {
            option.label().to_owned()
        };
        ui::popup_button(
            v,
            hits,
            [307.0, y, 153.0, 14.0],
            &label,
            Action::MountTarget(option),
        );
    }
    match &draft.prepared {
        Ok(_) => {
            ui::text(v, "Preview only", 307.0, 134.0, ui::INK, 36);
            ui::text(
                v,
                "Esc restores the original pose.",
                307.0,
                145.0,
                ui::MUTED,
                36,
            );
        }
        Err(error) => {
            crate::editor::build::feedback::draw_field_error(v, error, [307.0, 128.0], 35, 5);
        }
    }
    ui::button(
        v,
        hits,
        [307.0, 178.0, 74.0, 14.0],
        "Apply",
        Action::MountApply,
        draft.prepared.is_ok(),
    );
    ui::popup_button(
        v,
        hits,
        [386.0, 178.0, 74.0, 14.0],
        "Cancel",
        Action::ClosePopup,
    );
}
