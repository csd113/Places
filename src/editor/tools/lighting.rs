//! Contextual circuit membership, switch assignment and private lighting views.
use crate::editor::{
    App,
    actions::Popup,
    document::ObjectId,
    ui::{self, Action, Hit, Paint},
};

pub(in crate::editor) const WALL_SWITCH: &str = "home:wall_switch";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Command {
    Open,
    Fixture(usize),
    AllFixtures,
    Switch(usize),
    Page(bool),
    Apply,
    Unlink,
    Paint,
    Preview,
    NewSwitch,
}

#[derive(Default)]
pub(in crate::editor) struct Draft {
    pub fixtures: Vec<usize>,
    pub switch: Option<usize>,
    pub painting: bool,
    pub preview_off: bool,
    prior_authored: bool,
    page: usize,
    expected: Option<crate::editor::document::EditRevision>,
}

impl App {
    pub(in crate::editor) fn lighting_action(&mut self, action: Action) -> Result<bool, String> {
        let Action::Lighting(command) = action else {
            return Ok(false);
        };
        match command {
            Command::Open => self.open_lighting()?,
            Command::Fixture(index) => self.toggle_circuit_fixture(index),
            Command::AllFixtures => {
                let doc = self.document.as_ref().ok_or("Open a project first")?;
                self.lighting.fixtures = (0..doc.level().ceiling_lights.len()).collect();
            }
            Command::Switch(index) => self.lighting.switch = Some(index),
            Command::Page(next) => {
                self.lighting.page = if next {
                    self.lighting.page.saturating_add(1)
                } else {
                    self.lighting.page.saturating_sub(1)
                }
            }
            Command::Paint => {
                self.lighting.painting = true;
                self.popup = None;
                self.status =
                    "Click fixtures to toggle them. Circuits returns to assignment. Esc cancels."
                        .into();
            }
            Command::Apply | Command::Unlink => {
                let doc = self.document.as_mut().ok_or("Open a project first")?;
                if self.lighting.expected != Some(doc.revision()) {
                    return Err("Scene changed; reopen Circuits to refresh selection".into());
                }
                if command == Command::Apply {
                    doc.assign_circuit(
                        &self.lighting.fixtures,
                        self.lighting
                            .switch
                            .ok_or("Choose a switch prop or add a wall switch")?,
                    )?;
                } else {
                    doc.unlink_circuit(&self.lighting.fixtures)?;
                }
                self.lighting.expected = Some(doc.revision());
                self.changed();
                self.status =
                    "Circuit updated in one undo step. Test Map runs the switch and its lights."
                        .into();
            }
            Command::Preview => self.toggle_circuit_preview()?,
            Command::NewSwitch => self.start_switch_placement(true)?,
        }
        Ok(true)
    }

    pub(in crate::editor) fn switch_placed(&mut self, id: ObjectId) {
        if let ObjectId::Prop(index) = id
            && let Some(doc) = &self.document
        {
            self.lighting.switch = Some(index);
            self.lighting.expected = Some(doc.revision());
            self.popup = Some(Popup::Lighting);
            self.status = "Switch mounted. Choose its lights and apply the circuit.".into();
        }
    }

    pub(in crate::editor) fn reset_circuit_view(&mut self) {
        if std::mem::take(&mut self.lighting.preview_off) {
            self.viewport
                .set_environment_preview(self.lighting.prior_authored);
        }
        self.lighting.painting = false;
    }

    pub(in crate::editor) fn cancel_circuit_pick(&mut self) {
        let previewed = self.lighting.preview_off;
        if !previewed && !self.lighting.painting {
            return;
        }
        self.reset_circuit_view();
        self.lighting = Draft::default();
        if previewed {
            if let Some(document) = &self.document {
                self.viewport.rebuild(document.level());
            }
            self.status = "Circuit preview closed. Original lighting restored.".into();
        } else {
            self.status = "Fixture selection cancelled. Circuit assignments unchanged.".into();
        }
    }

    fn toggle_circuit_preview(&mut self) -> Result<(), String> {
        if self.lighting.preview_off {
            return self.open_lighting();
        }
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        if self.lighting.expected != Some(doc.revision()) {
            return Err("This circuit changed. Reopen it to preview.".into());
        }
        let mut level = doc.level().clone();
        for index in &self.lighting.fixtures {
            let light = level
                .ceiling_lights
                .get_mut(*index)
                .ok_or("Fixture no longer exists.")?;
            light.enabled = false;
        }
        self.lighting.prior_authored = self.viewport.environment_preview();
        self.lighting.preview_off = true;
        self.viewport.set_environment_preview(true);
        self.viewport.rebuild_draft(&level);
        self.popup = None;
        self.status =
            "Circuit preview only. Restore returns to the assignment. Esc cancels.".into();
        Ok(())
    }

    fn open_lighting(&mut self) -> Result<(), String> {
        let previewed = self.lighting.preview_off;
        let keep = previewed || self.lighting.painting;
        self.reset_circuit_view();
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        if previewed {
            self.viewport.rebuild(doc.level());
            self.status =
                "Restored the original lights and view. Apply to keep the assignment.".into();
        }
        if !keep || self.lighting.expected != Some(doc.revision()) {
            self.lighting = Draft::default();
            let selected_group = match self.selected {
                Some(ObjectId::Light(i)) => {
                    self.lighting.fixtures.push(i);
                    doc.level()
                        .ceiling_lights
                        .get(i)
                        .and_then(|l| l.switch_group.as_deref())
                }
                Some(ObjectId::Prop(i)) => {
                    self.lighting.switch = Some(i);
                    doc.level()
                        .props
                        .get(i)
                        .and_then(|p| p.light_switch.as_deref())
                }
                _ => None,
            };
            if let Some(group) = selected_group {
                self.lighting.fixtures = doc
                    .level()
                    .ceiling_lights
                    .iter()
                    .enumerate()
                    .filter_map(|(i, l)| (l.switch_group.as_deref() == Some(group)).then_some(i))
                    .collect();
                self.lighting.switch = doc
                    .level()
                    .props
                    .iter()
                    .position(|p| p.light_switch.as_deref() == Some(group));
            }
            self.lighting.expected = Some(doc.revision());
        }
        self.lighting.painting = false;
        self.popup = Some(Popup::Lighting);
        Ok(())
    }

    fn toggle_circuit_fixture(&mut self, index: usize) {
        if let Some(position) = self.lighting.fixtures.iter().position(|i| *i == index) {
            let _removed = self.lighting.fixtures.remove(position);
        } else {
            self.lighting.fixtures.push(index);
            self.lighting.fixtures.sort_unstable();
        }
    }

    pub(in crate::editor) fn paint_circuit_pick(&mut self, picked: Option<ObjectId>) -> bool {
        if !self.lighting.painting {
            return false;
        }
        if let Some(ObjectId::Light(index)) = picked {
            self.toggle_circuit_fixture(index);
            self.status = format!(
                "{} fixtures selected; Circuits to choose switch / Apply",
                self.lighting.fixtures.len()
            );
        }
        true
    }
}

pub(in crate::editor) fn toolbar(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    if app.popup.is_none() && app.document.is_some() {
        ui::button(
            v,
            hits,
            [110.0, 214.0, 106.0, 10.0],
            "Light circuits >",
            Action::Lighting(Command::Open),
            true,
        );
        if app.lighting.preview_off {
            ui::button(
                v,
                hits,
                [228.0, 214.0, 138.0, 10.0],
                "Restore and edit circuit",
                Action::Lighting(Command::Preview),
                true,
            );
            ui::text(v, "CIRCUIT OFF IN PREVIEW", 110.0, 200.0, ui::INK, 60);
        }
        if app.lighting.painting {
            ui::text(
                v,
                "PAINT FIXTURES / Circuits to apply / Esc cancels",
                110.0,
                188.0,
                ui::INK,
                60,
            );
        }
    }
}

fn selection_prompt(app: &App) -> &'static str {
    if app
        .lighting
        .switch
        .and_then(|index| app.document.as_ref()?.level().props.get(index))
        .is_some_and(|prop| prop.electrical_panel.is_some())
    {
        "Panel: select unlinked, initially on fixtures."
    } else {
        "Select fixtures, choose a fixed prop switch, Apply."
    }
}

pub(in crate::editor) fn draw(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::rect(v, [112.0, 40.0, 364.0, 178.0], [0.07, 0.10, 0.13, 1.0]);
    ui::text(v, "LIGHT CIRCUITS", 120.0, 47.0, ui::INK, 60);
    ui::text(v, selection_prompt(app), 120.0, 58.0, ui::MUTED, 80);
    let Some(doc) = &app.document else {
        return;
    };
    draw_members(app, doc, v, hits);
    let page_count = doc
        .level()
        .props
        .len()
        .max(doc.level().ceiling_lights.len())
        .div_ceil(6)
        .max(1);
    for (x, label, cmd, enabled) in [
        (
            120.0,
            "Previous",
            Command::Page(false),
            app.lighting.page > 0,
        ),
        (
            185.0,
            "Next",
            Command::Page(true),
            app.lighting.page.saturating_add(1) < page_count,
        ),
        (250.0, "Paint", Command::Paint, true),
        (315.0, "New switch", Command::NewSwitch, true),
        (
            380.0,
            "All fixtures",
            Command::AllFixtures,
            !doc.level().ceiling_lights.is_empty(),
        ),
    ] {
        ui::button(
            v,
            hits,
            [x, 156.0, 62.0, 12.0],
            label,
            Action::Lighting(cmd),
            enabled,
        );
    }
    ui::text(
        v,
        &format!("{} fixtures selected", app.lighting.fixtures.len()),
        120.0,
        174.0,
        ui::MUTED,
        78,
    );
    for (x, label, cmd) in [
        (120.0, "Assign switch", Command::Apply),
        (211.0, "Unlink", Command::Unlink),
        (
            285.0,
            if app.lighting.preview_off {
                "Preview on"
            } else {
                "Preview off"
            },
            Command::Preview,
        ),
    ] {
        ui::button(
            v,
            hits,
            [x, 188.0, if x < 200.0 { 86.0 } else { 70.0 }, 13.0],
            label,
            Action::Lighting(cmd),
            !app.lighting.fixtures.is_empty(),
        );
    }
    ui::button(
        v,
        hits,
        [391.0, 188.0, 73.0, 13.0],
        "Close",
        Action::ClosePopup,
        true,
    );
}

fn draw_members(app: &App, doc: &crate::editor::Document, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let ids = doc.level().light_instance_ids();
    for (row, (index, light)) in doc
        .level()
        .ceiling_lights
        .iter()
        .enumerate()
        .skip(app.lighting.page.saturating_mul(6))
        .take(6)
        .enumerate()
    {
        let name = ids.get(index).map_or("fixture", String::as_str);
        let label = format!(
            "{} {}{}",
            if app.lighting.fixtures.contains(&index) {
                "[x]"
            } else {
                "[ ]"
            },
            name,
            if light.switch_group.is_some() {
                " / linked"
            } else {
                ""
            }
        );
        let y = f32::from(u16::try_from(row).unwrap_or(0)).mul_add(13.0, 74.0);
        ui::button(
            v,
            hits,
            [120.0, y, 176.0, 11.0],
            &label,
            Action::Lighting(Command::Fixture(index)),
            true,
        );
    }
    for (row, (index, prop)) in doc
        .level()
        .props
        .iter()
        .enumerate()
        .skip(app.lighting.page.saturating_mul(6))
        .take(6)
        .enumerate()
    {
        let label = format!(
            "{} {}",
            if app.lighting.switch == Some(index) {
                ">"
            } else {
                " "
            },
            prop.id.as_deref().unwrap_or(&prop.model)
        );
        let y = f32::from(u16::try_from(row).unwrap_or(0)).mul_add(13.0, 74.0);
        ui::button(
            v,
            hits,
            [302.0, y, 164.0, 11.0],
            &label,
            Action::Lighting(Command::Switch(index)),
            prop.physics.is_none() && prop.float.is_none() && prop.animated_door.is_none(),
        );
    }
}
