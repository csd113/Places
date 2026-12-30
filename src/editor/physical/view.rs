//! A compact prop inspector with one shared draft and explicit Apply.

mod appearance;
mod collider;
mod mechanism;
mod model;

use super::{App, Axis, Command, Draft, Field, Flag, List, Page};
use crate::editor::ui::{self, ACCENT, Action, Hit, INK, MUTED, PANEL, Paint};
use crate::engine::physics::BodyMotion;

struct Sheet<'a, 'v> {
    app: &'a App,
    draft: &'a Draft,
    v: &'a mut Paint<'v>,
    hits: &'a mut Vec<Hit>,
}

pub(super) fn draw(app: &App, draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::dim_window(app, v, 0.62);
    ui::rect(v, [8.0, 5.0, 464.0, 262.0], PANEL);
    ui::text(v, "PROP DETAILS", 16.0, 15.0, ACCENT, 20);
    ui::text_px(v, &draft.model.id, 110.0, 15.0, INK, 260.0);
    ui::text_px(
        v,
        &format!("Scale  {}", draft.model.scale),
        380.0,
        15.0,
        MUTED,
        84.0,
    );
    let mut sheet = Sheet {
        app,
        draft,
        v,
        hits,
    };
    if draft.picker.is_some() {
        sheet.appearance();
        return;
    }
    for (row, (page, title)) in [
        (Page::Body, "Body"),
        (Page::Contacts, "Contacts"),
        (Page::Collider, "Shape"),
        (Page::Part, "Compound parts"),
        (Page::Water, "Water"),
        (Page::Model, "Model"),
        (Page::Materials, "Materials"),
        (Page::Lights, "Lights"),
        (Page::Source, "Light details"),
        (Page::Mechanism, "Mechanism"),
    ]
    .into_iter()
    .filter(|(page, _)| *page != Page::Mechanism || draft.mechanism_available())
    .enumerate()
    {
        let step = if draft.mechanism_available() {
            17.5
        } else {
            19.5
        };
        let y = f32::from(u16::try_from(row).unwrap_or_default()).mul_add(step, 31.0);
        sheet.choice(
            [16.0, y, 86.0],
            title,
            Command::Page(page),
            draft.page == page,
            true,
        );
    }
    match draft.page {
        Page::Body => sheet.body(),
        Page::Contacts => sheet.contacts(),
        Page::Collider => sheet.collider(),
        Page::Part => sheet.part(),
        Page::Water => sheet.water(),
        Page::Model => sheet.model(),
        Page::Materials => sheet.materials(),
        Page::Lights => sheet.lights(),
        Page::Source => sheet.light_details(),
        Page::Mechanism => sheet.mechanism(),
    }
    sheet.feedback();
    sheet.control([110.0, 242.0, 114.0], "Check draft", Command::Check, true);
    sheet.control([230.0, 242.0, 114.0], "Apply changes", Command::Apply, true);
    ui::popup_button(
        sheet.v,
        sheet.hits,
        [350.0, 242.0, 114.0, 16.0],
        "Cancel",
        Action::ClosePopup,
    );
}

impl Sheet<'_, '_> {
    fn control(&mut self, [x, y, w]: [f32; 3], label: &str, command: Command, enabled: bool) {
        ui::button(
            self.v,
            self.hits,
            [x, y, w, 16.0],
            label,
            Action::Physical(command),
            enabled,
        );
    }

    fn choice(
        &mut self,
        bounds: [f32; 3],
        label: &str,
        command: Command,
        selected: bool,
        enabled: bool,
    ) {
        self.control(bounds, label, command, enabled);
        if selected {
            let [x, y, w] = bounds;
            ui::rect(self.v, [x, y + 14.7, w, 1.3], ACCENT);
            if let Some(hit) = self.hits.last_mut() {
                hit.label.push_str(" (selected)");
            }
        }
    }

    fn toggle(&mut self, bounds: [f32; 3], label: &str, flag: Flag, on: bool, enabled: bool) {
        let state = if on { "On" } else { "Off" };
        self.choice(
            bounds,
            &format!("{label}  {state}"),
            Command::Toggle(flag),
            on,
            enabled,
        );
    }

    fn field(&mut self, [x, y, w]: [f32; 3], title: &str, field: Field) {
        let input = self
            .draft
            .active
            .as_ref()
            .filter(|active| active.field == field);
        let value = input.map_or_else(
            || self.draft.value(field).unwrap_or_default(),
            |active| active.text.clone(),
        );
        let label = if value.is_empty() { "Default" } else { &value };
        let color = if input.is_some() { ACCENT } else { MUTED };
        ui::text_px(self.v, title, x, y, color, w);
        self.choice(
            [x, y + 9.0, w],
            label,
            Command::Input(field),
            input.is_some(),
            true,
        );
        if let Some(hit) = self.hits.last_mut() {
            hit.label = format!("{title}  {label}");
        }
    }

    fn triplet(&mut self, y: f32, titles: [&str; 3], field: fn(Axis) -> Field) {
        for ((x, axis), title) in [(110.0, Axis::X), (230.0, Axis::Y), (350.0, Axis::Z)]
            .into_iter()
            .zip(titles)
        {
            self.field([x, y, 114.0], title, field(axis));
        }
    }

    fn note(&mut self, y: f32, message: &str) {
        ui::text_px(self.v, message, 110.0, y, MUTED, 354.0);
    }

    fn warning(&mut self, y: f32, message: &str) {
        crate::editor::operation_feedback::draw_field_error(self.v, message, [110.0, y], 75, 3);
    }

    fn feedback(&mut self) {
        ui::rect(self.v, [16.0, 209.0, 448.0, 0.5], MUTED);
        if let Some(error) = self.draft.error.as_deref() {
            crate::editor::operation_feedback::draw_field_error(
                self.v,
                error,
                [16.0, 213.0],
                94,
                3,
            );
        } else if let Some(input) = &self.draft.active {
            let help = if input.replace {
                "Type to replace"
            } else {
                "Enter to finish"
            };
            ui::text_px(
                self.v,
                &format!("{help}   {}", input.text),
                16.0,
                218.0,
                ACCENT,
                448.0,
            );
            ui::text_px(
                self.v,
                "Tab moves focus. Clear optional fields to restore defaults.",
                16.0,
                229.0,
                MUTED,
                448.0,
            );
        } else if self.draft.checked {
            ui::text(
                self.v,
                "Draft valid. Run Safety for scene contacts and Test Map for interaction.",
                16.0,
                221.0,
                ACCENT,
                106,
            );
        } else {
            ui::text(
                self.v,
                "Changes stay here until Apply. Esc cancels the whole edit.",
                16.0,
                221.0,
                MUTED,
                100,
            );
        }
    }

    fn body(&mut self) {
        let draft = self.draft;
        let properties = &draft.properties;
        let motion = properties.physics.as_ref().map(|body| body.motion);
        for (x, target, title) in [
            (110.0, None, "Scenery"),
            (200.0, Some(BodyMotion::Fixed), "Fixed"),
            (290.0, Some(BodyMotion::Dynamic), "Dynamic"),
            (380.0, Some(BodyMotion::Kinematic), "Kinematic"),
        ] {
            self.choice(
                [x, 31.0, 84.0],
                title,
                Command::Motion(target),
                motion == target,
                target.is_none_or(|kind| draft.unavailable(kind).is_none()),
            );
        }
        let detail = match motion {
            None => "Scenery has no rigid body. Solid controls the player's fixed box.",
            Some(BodyMotion::Fixed) => {
                "Physics locked. A rigid shape blocks loose props. Solid blocks the player."
            }
            Some(BodyMotion::Dynamic) => {
                "Loads at rest. Interactions or a group trigger can wake this body."
            }
            Some(BodyMotion::Kinematic) => {
                "Externally driven pose. Gravity, pickup and water forces are unavailable."
            }
        };
        self.note(56.0, detail);
        let moving = motion.is_some_and(BodyMotion::is_movable);
        self.toggle(
            [110.0, 73.0, 114.0],
            "Solid",
            Flag::Solid,
            properties.solid,
            !moving,
        );
        self.toggle(
            [230.0, 73.0, 114.0],
            "Custom size",
            Flag::Size,
            properties.size.is_some(),
            properties.span.is_none(),
        );
        self.toggle(
            [350.0, 73.0, 114.0],
            "Occlusion",
            Flag::Occludes,
            properties.occludes,
            true,
        );
        if properties.size.is_some() {
            self.triplet(
                98.0,
                ["Box width X (m)", "Box height Y (m)", "Box depth Z (m)"],
                Field::Size,
            );
        } else {
            self.note(
                105.0,
                "Using installed contact dimensions. The shape editor uses measured mesh bounds.",
            );
        }
        if moving {
            self.note(
                131.0,
                "Movable contacts follow the rigid body. The Solid choice is retained.",
            );
        } else if properties.span.is_some() {
            self.note(
                131.0,
                "Span owns the source width. Disable it on Model before clearing the size.",
            );
        }
        self.pickup_policy();
    }

    fn pickup_policy(&mut self) {
        let draft = self.draft;
        let properties = &draft.properties;
        if let Some(reason) = draft.unavailable(BodyMotion::Dynamic) {
            self.warning(148.0, reason);
            return;
        }
        if let Some(body) = &properties.physics {
            let allowed = draft
                .model
                .moving
                .as_ref()
                .is_ok_and(|profile| profile.pickup);
            let pickup = properties.editor_locked_pickup.unwrap_or(body.pickup);
            let label = if body.motion == BodyMotion::Fixed {
                "Pickup when unlocked"
            } else {
                "Allow pickup"
            };
            self.toggle(
                [110.0, 149.0, 174.0],
                label,
                Flag::Pickup,
                pickup,
                allowed && body.motion != BodyMotion::Kinematic,
            );
            self.toggle(
                [290.0, 149.0, 174.0],
                "NPC movement only",
                Flag::NpcOnly,
                body.npc_only_movement,
                body.motion == BodyMotion::Dynamic,
            );
            if body.npc_only_movement {
                self.note(
                    174.0,
                    "Only NPCs can move this body. The saved player pickup choice is retained.",
                );
            } else if !allowed {
                self.note(174.0, "The installed model does not allow pickup.");
            } else {
                self.note(
                    174.0,
                    "NPC-only movement requires Dynamic. Carry sockets belong to actors.",
                );
            }
            let fitted = self
                .app
                .catalog
                .fitted_pickup_physics(&draft.model.id, body);
            if let Some(ballast) = fitted.ballast {
                let [x, y, z] = ballast.position;
                self.note(
                    190.0,
                    &format!(
                        "Installed ballast  {:.1}% of mass at ({x:.3}, {y:.3}, {z:.3}) m",
                        ballast.fraction * 100.0
                    ),
                );
            }
        } else {
            self.note(
                149.0,
                "Choose Fixed to lock contacts or Dynamic to enable pickup and forces.",
            );
            self.note(
                164.0,
                "Kinematic supports scripted motion. It does not add a controller.",
            );
            self.note(
                179.0,
                "Tool pickups, breakable stock and actor sockets use their own capabilities.",
            );
        }
    }

    fn contacts(&mut self) {
        let Ok(body) = self.draft.body() else {
            self.note(
                35.0,
                "Choose Fixed, Dynamic or Kinematic on Body to edit contact response.",
            );
            return;
        };
        self.field([110.0, 31.0, 114.0], "Mass (kg)", Field::Mass);
        self.field([230.0, 31.0, 114.0], "Friction  0 to 2", Field::Friction);
        self.field([350.0, 31.0, 114.0], "Restitution  0 to 1", Field::Bounce);
        self.field(
            [110.0, 65.0, 174.0],
            "Linear damping  0 to 100",
            Field::LinearDamping,
        );
        self.field(
            [290.0, 65.0, 174.0],
            "Angular damping  0 to 100",
            Field::AngularDamping,
        );
        self.note(
            98.0,
            "Mass is 0.001 to 1000 kg. Fixed and driven poses ignore force response.",
        );
        if body.motion.is_movable() {
            self.field(
                [110.0, 115.0, 354.0],
                "Activation and reset group",
                Field::Group,
            );
            self.control(
                [110.0, 147.0, 84.0],
                "< Previous",
                Command::Previous(List::Group),
                true,
            );
            self.control(
                [200.0, 147.0, 84.0],
                "Next >",
                Command::Next(List::Group),
                true,
            );
            self.control(
                [290.0, 147.0, 84.0],
                "New group",
                Command::Add(List::Group),
                true,
            );
            self.control(
                [380.0, 147.0, 84.0],
                "Clear",
                Command::Remove(List::Group),
                body.reset_group.is_some(),
            );
            self.note(
                172.0,
                "Use up to 64 letters, digits, hyphens or underscores. Shared groups act together.",
            );
            self.note(
                187.0,
                "Link Activate or Reset in Events. A reset restores the authored pose.",
            );
        } else {
            self.note(123.0, "Activation and reset groups require a movable body.");
        }
    }

    fn water(&mut self) {
        let properties = &self.draft.properties;
        if let Some(body) = &properties.physics {
            if body.motion != BodyMotion::Dynamic {
                self.note(
                    36.0,
                    "Water forces require Dynamic. Surface float requires ordinary scenery.",
                );
                return;
            }
            self.toggle(
                [110.0, 31.0, 174.0],
                "Override drag",
                Flag::Drag,
                body.water.is_some(),
                true,
            );
            if body.water.is_some() {
                self.field([110.0, 59.0, 114.0], "Displacement (m3)", Field::Volume);
                self.field([230.0, 59.0, 114.0], "Linear drag", Field::LinearDrag);
                self.field([350.0, 59.0, 114.0], "Angular drag", Field::AngularDrag);
            }
            self.note(
                98.0,
                "Leave displacement empty to use solid collider volume. Drag runs from 0 to 100.",
            );
            self.note(
                114.0,
                "Volume scales cubically. The limit is 0.1 m3 per kg before and after scaling.",
            );
            self.note(130.0, "Dynamic bodies interact with enabled swimming water. They do not follow a bob path.");
        } else {
            let allowed = properties.span.is_none()
                && properties.material_overrides.is_empty()
                && properties.character_texture.is_none()
                && self.draft.model.fixed_error.is_none();
            self.toggle(
                [110.0, 31.0, 174.0],
                "Surface float",
                Flag::Float,
                properties.float.is_some(),
                allowed || properties.float.is_some(),
            );
            if !allowed {
                self.warning(62.0, "Surface float requires upright scenery without a span, material overrides, skin or another pose owner.");
            } else if properties.float.is_some() {
                self.field([110.0, 58.0, 114.0], "Draft (m)", Field::DraftDepth);
                self.field([230.0, 58.0, 114.0], "Bob (m)", Field::Bob);
                self.field([350.0, 58.0, 114.0], "Bob period (s)", Field::BobSeconds);
                self.field([110.0, 91.0, 114.0], "Heel (degrees)", Field::Heel);
                self.field([230.0, 91.0, 114.0], "Heel period (s)", Field::HeelSeconds);
                self.field([350.0, 91.0, 114.0], "Phase  0 to 1", Field::Phase);
                self.note(130.0, "Keep the swept hull inside one water volume. Clear phase for a per-prop phase.");
                self.note(
                    146.0,
                    "Set a positive draft below the waterline and at most 45 degrees of heel.",
                );
            } else {
                self.note(
                    58.0,
                    "Follow the water surface at a fixed X/Z. Set Dynamic for physical buoyancy.",
                );
            }
        }
    }
}
