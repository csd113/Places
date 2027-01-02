//! A direct route from reusable timing to level starts and actual disguises.
//! Placement leaves the viewport uncovered between its two control strips.
mod models;
pub(in crate::editor) use models::image_rect;

use super::{self as ui, Action, Hit, Paint, components, safety::wrapped};
use crate::editor::{
    App,
    build::feedback::draw_field_error,
    tools::prop_hunt::{Command as C, Field, Panel, Phase, Section, Slot, Team, rules},
};
use crate::engine::level::{LevelDef, zombie_horde};

struct Sheet<'a, 'v> {
    v: &'a mut Paint<'v>,
    hits: &'a mut Vec<Hit>,
}

impl Sheet<'_, '_> {
    fn button(&mut self, bounds: [f32; 4], label: &str, command: C, enabled: bool) {
        ui::button(
            self.v,
            self.hits,
            bounds,
            label,
            Action::PropHunt(command),
            enabled,
        );
    }

    fn header(&mut self, panel: &Panel, enabled: bool) {
        ui::rect(self.v, [9.0, 11.0, 462.0, 250.0], ui::PANEL);
        ui::text(self.v, "Prop Hunt", 18.0, 24.0, ui::ACCENT, 12);
        for (x, section, label) in [
            (71.0, Section::Rules, "Round rules"),
            (147.0, Section::Starts, "Team starts"),
            (223.0, Section::Models, "Disguises"),
        ] {
            self.button(
                [x, 19.0, 72.0, 16.0],
                label,
                C::Section(section),
                enabled || section == Section::Rules,
            );
            if panel.section == section {
                ui::rect(self.v, [x, 35.0, 72.0, 1.4], ui::ACCENT);
            }
        }
        ui::popup_button(
            self.v,
            self.hits,
            [324.0, 19.0, 77.0, 16.0],
            "Game Modes",
            Action::Components(components::Section::Modes.first()),
        );
        ui::popup_button(
            self.v,
            self.hits,
            [405.0, 19.0, 57.0, 16.0],
            "Done",
            Action::ClosePopup,
        );
    }

    fn durations(&mut self, settings: &crate::engine::game_mode::PropHuntRules) {
        for (y, label, phase, seconds, hint) in [
            (
                82.0,
                "Setup",
                Phase::Setup,
                settings.setup_seconds,
                "Hunters wait while Props choose a disguise.",
            ),
            (
                104.0,
                "Hunt",
                Phase::Hunt,
                settings.hunt_seconds,
                "Hunters use the Use action to tag live Props.",
            ),
        ] {
            self.button(
                [18.0, y, 111.0, 16.0],
                &format!("{label}   {seconds} s"),
                C::Edit(Field::Duration(phase)),
                true,
            );
            ui::text(self.v, hint, 138.0, y + 4.5, ui::INK, 80);
        }
    }

    fn rules(&mut self, panel: &Panel, level: &LevelDef) {
        let active = rules(level);
        let horde = zombie_horde::enabled(level);
        self.button(
            [18.0, 52.0, 111.0, 16.0],
            if active.is_some() {
                "Disable Prop Hunt"
            } else {
                "Enable Prop Hunt"
            },
            C::Enable(active.is_none()),
            !horde,
        );
        let message = if horde {
            "Disable Zombie Horde in Game Modes before enabling Prop Hunt."
        } else if active.is_some() {
            "Disabling resets rules and keeps local starts. Undo restores rules."
        } else {
            "Two teams. Hide as a prop, or find and tag every player."
        };
        ui::text(
            self.v,
            message,
            138.0,
            57.0,
            if horde { ui::ERROR } else { ui::INK },
            80,
        );
        if let Some(settings) = active {
            self.durations(settings);
            let seats = level
                .prop_hunt
                .as_ref()
                .map_or(0, crate::engine::game_mode::PropHuntDef::capacity);
            ui::text(
                self.v,
                &format!(
                    "{} Hunter starts   /   {} Prop starts   /   {seats} seats   /   {} allowed models",
                    Team::Hunter.poses(level).len(),
                    Team::Prop.poses(level).len(),
                    settings.models.len()
                ),
                18.0,
                137.0,
                ui::INK,
                110,
            );
            self.button([18.0, 157.0, 111.0, 15.0], "Check setup", C::Refresh, true);
            ui::text(
                self.v,
                if panel.blocker.is_some() {
                    "Draft - save now or fix the issue below to play."
                } else {
                    "Setup ready. Build verifies the installed assets."
                },
                138.0,
                161.0,
                if panel.blocker.is_some() {
                    ui::ERROR
                } else {
                    ui::ACCENT
                },
                80,
            );
        } else {
            wrapped(
                self.v,
                "Choose a head start and a hunt duration. Add one or two starts for each team, then allow models from the objects already in this level.",
                [18.0, 90.0],
                ui::INK,
                108,
                4,
            );
            wrapped(
                self.v,
                "Props win by surviving until time runs out. Hunters win by finding and tagging every Prop. Players swap roles after the round.",
                [18.0, 135.0],
                ui::MUTED,
                108,
                4,
            );
        }
        self.feedback(panel, 182.0);
        wrapped(
            self.v,
            "Game Modes saves a reusable copy of the round rules and allowed models. Start positions always belong to this level.",
            [18.0, 229.0],
            ui::MUTED,
            108,
            2,
        );
    }

    fn feedback(&mut self, panel: &Panel, y: f32) {
        if let Some(problem) = panel.error.as_ref().or(panel.blocker.as_ref()) {
            draw_field_error(self.v, problem, [18.0, y], 106, 4);
        }
    }

    fn teams(&mut self, panel: &Panel, level: &LevelDef) {
        ui::text(
            self.v,
            "Choose a start to preview, move or turn it. Remove is undoable.",
            18.0,
            53.0,
            ui::INK,
            108,
        );
        for (team, top) in [(Team::Hunter, 70.0), (Team::Prop, 132.0)] {
            let poses = team.poses(level);
            for index in 0..=poses.len().min(1) {
                let slot = Slot { team, index };
                let y = if index == 0 { top } else { top + 25.0 };
                if let Some(pose) = poses.get(index) {
                    let label = format!(
                        "{}    X {}    Z {}    Facing {} deg",
                        slot.label(),
                        pose.x,
                        pose.z,
                        pose.yaw_degrees
                    );
                    self.button([18.0, y, 350.0, 19.0], &label, C::Start(slot), true);
                    self.button([374.0, y, 88.0, 19.0], "Remove", C::Remove(slot), true);
                } else {
                    self.button(
                        [18.0, y, 350.0, 19.0],
                        &format!("+ Place {} start", slot.label()),
                        C::Start(slot),
                        true,
                    );
                }
            }
        }
        wrapped(
            self.v,
            "Each pair adds two seats. Teams swap at the end of a round, so both need enough clear starts.",
            [18.0, 186.0],
            ui::MUTED,
            108,
            2,
        );
        self.feedback(panel, 214.0);
    }

    fn start(&mut self, panel: &Panel) {
        let Some(start) = &panel.start else {
            return;
        };
        ui::rect(self.v, [9.0, 6.0, 462.0, 44.0], ui::PANEL);
        ui::rect(self.v, [9.0, 216.0, 462.0, 50.0], ui::PANEL);
        ui::text(
            self.v,
            &format!("{} start", start.slot.label()),
            18.0,
            15.0,
            ui::ACCENT,
            16,
        );
        for (x, key, field, value) in [
            (89.0, "X", Field::X, start.pose.x),
            (181.0, "Z", Field::Z, start.pose.z),
            (273.0, "Facing", Field::Facing, start.pose.yaw_degrees),
        ] {
            self.button(
                [x, 11.0, 89.0, 15.0],
                &format!("{key}  {value}"),
                C::Edit(field),
                true,
            );
        }
        self.button([366.0, 11.0, 46.0, 15.0], "-15 deg", C::Turn(false), true);
        self.button([416.0, 11.0, 46.0, 15.0], "+15 deg", C::Turn(true), true);
        ui::text(
            self.v,
            if start.picking {
                "Click a visible floor, or keep the preview position and enter X/Z."
            } else {
                "Arrow shows facing. Zero degrees faces -Z. Select Pick floor to move."
            },
            18.0,
            33.0,
            ui::INK,
            108,
        );
        if let Some(problem) = panel.error.as_ref().or(start.error.as_ref()) {
            draw_field_error(self.v, problem, [18.0, 220.0], 106, 2);
        } else {
            ui::text(
                self.v,
                "Safe standing space. Apply saves this position and facing as one undo step.",
                18.0,
                224.0,
                ui::ACCENT,
                108,
            );
        }
        self.button(
            [18.0, 243.0, 99.0, 16.0],
            if start.picking {
                "Keep position"
            } else {
                "Pick floor"
            },
            C::PickFloor,
            true,
        );
        self.button(
            [121.0, 243.0, 80.0, 16.0],
            if start.framed {
                "Restore view"
            } else {
                "Frame start"
            },
            C::Frame,
            start.can_frame(),
        );
        self.button([297.0, 243.0, 74.0, 16.0], "Cancel", C::CancelStart, true);
        self.button(
            [375.0, 243.0, 87.0, 16.0],
            "Apply start",
            C::ApplyStart,
            !start.picking && start.error.is_none(),
        );
    }

    fn number(&mut self, panel: &Panel) {
        let Some(input) = &panel.input else {
            return;
        };
        let title = match input.field {
            Field::Duration(Phase::Setup) => "Setup duration in seconds (5 to 300)",
            Field::Duration(Phase::Hunt) => "Hunt duration in seconds (10 to 1800)",
            Field::X => "Start X in metres",
            Field::Z => "Start Z in metres",
            Field::Facing => "Facing in degrees, clockwise from -Z",
            Field::Search => return,
        };
        ui::rect(self.v, [86.0, 71.0, 308.0, 130.0], ui::PANEL);
        ui::text(self.v, title, 97.0, 82.0, ui::INK, 71);
        ui::rect(self.v, [97.0, 99.0, 286.0, 19.0], ui::SURFACE);
        let tail = input
            .text
            .chars()
            .skip(input.text.chars().count().saturating_sub(67))
            .collect::<String>();
        ui::text(
            self.v,
            &format!("{tail}|"),
            102.0,
            105.0,
            if input.replace { ui::ACCENT } else { ui::INK },
            68,
        );
        if let Some(problem) = &panel.error {
            draw_field_error(self.v, problem, [97.0, 126.0], 70, 4);
        } else {
            ui::text(
                self.v,
                "Type to replace. Enter confirms and Esc cancels.",
                97.0,
                129.0,
                ui::MUTED,
                70,
            );
        }
        self.button([222.0, 173.0, 77.0, 16.0], "Cancel", C::CancelInput, true);
        self.button([303.0, 173.0, 80.0, 16.0], "Set value", C::Confirm, true);
    }
}

pub(in crate::editor) fn draw(app: &App, panel: &Panel, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let Some(doc) = &app.document else {
        return;
    };
    let mut sheet = Sheet { v, hits };
    if panel
        .input
        .as_ref()
        .is_some_and(|input| input.field != Field::Search)
    {
        ui::dim_window(app, sheet.v, 0.5);
        sheet.number(panel);
    } else if panel.start.is_some() {
        sheet.start(panel);
    } else {
        ui::dim_window(app, sheet.v, 0.55);
        let level = doc.level();
        sheet.header(panel, rules(level).is_some());
        match panel.section {
            Section::Rules => sheet.rules(panel, level),
            Section::Starts => sheet.teams(panel, level),
            Section::Models => sheet.models(app, panel),
        }
    }
}
