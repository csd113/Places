//! Fitted model appearance and per-instance local light sources.

use super::{Command, Field, Flag, List, Sheet};
use crate::editor::ui::{self, ACCENT, INK};
use crate::engine::level::{LightShapeKind, MAX_PROP_LIGHTS};
use crate::engine::lighting::LightFalloff;
use crate::engine::props::extractor_hood;

impl Sheet<'_, '_> {
    pub(super) fn model(&mut self) {
        let draft = self.draft;
        let properties = &draft.properties;
        self.field(
            [110.0, 31.0, 354.0],
            "Display name  /  blank uses the model ID",
            Field::Name,
        );
        if draft.model.id == extractor_hood::MODEL {
            self.field([110.0, 69.0, 174.0], "Chimney height (m)", Field::Chimney);
            self.note(
                104.0,
                "Measure from the hood underside before uniform scale. Range 0.43 to 4 m.",
            );
            self.note(
                120.0,
                "Clear for the installed fit. Keep this model upright and non-solid.",
            );
            return;
        }
        if matches!(
            draft.model.id.as_str(),
            "mannequin" | "core:mannequin_black"
        ) {
            if let Err(reason) = draft.asset_allowed(List::Texture) {
                self.warning(69.0, reason);
                return;
            }
            self.asset(
                69.0,
                List::Texture,
                Field::Texture,
                "Fitted character texture ID",
                properties.character_texture.is_some(),
            );
            self.note(
                125.0,
                "Choose an installed opaque 1024 x 1024 skin for the shared mannequin UV layout.",
            );
            self.note(141.0, "The model, rig and animations stay unchanged.");
            return;
        }
        let allowed = draft.model.static_only
            && properties.physics.is_none()
            && properties.float.is_none()
            && draft.model.fixed_error.is_none();
        self.toggle(
            [110.0, 69.0, 174.0],
            "Fit a span",
            Flag::Span,
            properties.span.is_some(),
            allowed || properties.span.is_some(),
        );
        if !allowed {
            self.warning(98.0,"Span requires upright scenery without rigid physics, floating motion, entity components or bindings.");
        } else if properties.span.is_some() {
            self.field([110.0, 98.0, 114.0], "Source X (m)", Field::SourceLength);
            self.field([230.0, 98.0, 114.0], "Target X (m)", Field::Length);
            self.field([350.0, 98.0, 114.0], "Rise (m)", Field::Rise);
            self.note(
                138.0,
                "Source length also sets contact width. Rise runs from negative X to positive X.",
            );
            self.note(
                154.0,
                "Use a 0.1 to 4 length ratio and a maximum of 32 m after scale.",
            );
        } else {
            self.note(
                99.0,
                "Stretch a static module along its own X axis and set a signed rise.",
            );
            self.note(115.0, "Use Pose for position, scale, yaw, pitch and roll.");
        }
    }

    fn asset(&mut self, y: f32, list: List, field: Field, label: &str, assigned: bool) {
        self.field([110.0, y, 354.0], label, field);
        self.control([110.0, y + 29.0, 90.0], "Browse...", Command::Browse, true);
        self.control(
            [205.0, y + 29.0, 67.0],
            "< Previous",
            Command::Previous(list),
            true,
        );
        self.control([277.0, y + 29.0, 67.0], "Next >", Command::Next(list), true);
        self.control(
            [350.0, y + 29.0, 114.0],
            "Restore original",
            Command::Remove(list),
            assigned
                || self
                    .draft
                    .active
                    .as_ref()
                    .is_some_and(|input| input.field == field && !input.text.is_empty()),
        );
    }

    pub(super) fn materials(&mut self) {
        let draft = self.draft;
        let properties = &draft.properties;
        let slots = draft.model.slots;
        if slots == 0 {
            let reason = if draft.model.asset.is_some() {
                "This model has no installed material slots to override."
            } else {
                "Wait for the model preview and reopen the prop to inspect its material slots."
            };
            self.warning(35.0, reason);
            return;
        }
        self.field(
            [110.0, 31.0, 114.0],
            &format!("Slot  0 to {}", slots.saturating_sub(1)),
            Field::Slot,
        );
        self.control(
            [230.0, 40.0, 114.0],
            "< Previous slot",
            Command::Previous(List::Slot),
            slots > 1,
        );
        self.control(
            [350.0, 40.0, 114.0],
            "Next slot >",
            Command::Next(List::Slot),
            slots > 1,
        );
        if draft.asset_allowed(List::Material).is_ok() {
            self.asset(
                66.0,
                List::Material,
                Field::Material,
                "Installed material ID  /  retains fitted UVs",
                properties.material_overrides.contains_key(&draft.slot),
            );
        } else {
            self.note(
                73.0,
                "Material replacement requires ordinary static scenery without components,",
            );
            self.note(
                85.0,
                "bindings, a character texture, physics, floating or shadow-only rendering.",
            );
        }
        let emission = properties.emission_overrides.get(&draft.slot);
        self.toggle(
            [110.0, 122.0, 114.0],
            "Emission",
            Flag::Emission,
            emission.is_some(),
            draft.model.light_control || emission.is_some(),
        );
        if let Some(value) = emission {
            self.field([230.0, 113.0, 114.0], "Strength  0 to 8", Field::Emission);
            let [r, g, b] = value.color.map(|channel| channel.clamp(0.0, 1.0));
            ui::rect(self.v, [350.0, 122.0, 114.0, 16.0], [r, g, b, 1.0]);
            self.triplet(148.0, ["Red", "Green", "Blue"], Field::EmissionColor);
            self.note(
                185.0,
                "Linear colour runs from 0 to 1. Slot emission retains the fitted artwork.",
            );
        } else if !draft.model.light_control {
            self.note(
                150.0,
                "Add a Light component to a fixed prop before enabling luminous slots.",
            );
        }
    }

    fn sources(&mut self) -> bool {
        let draft = self.draft;
        let count = draft.properties.lights.len();
        let allowed = !draft
            .properties
            .physics
            .as_ref()
            .is_some_and(|body| body.motion.is_movable())
            && draft.model.id != extractor_hood::MODEL;
        let number = if count == 0 {
            0
        } else {
            draft.light.saturating_add(1)
        };
        ui::text(
            self.v,
            &format!("Source {number} / {count}"),
            110.0,
            36.0,
            INK,
            20,
        );
        self.control(
            [193.0, 31.0, 54.0],
            "< Prev",
            Command::Previous(List::Light),
            count > 1,
        );
        self.control(
            [252.0, 31.0, 54.0],
            "Next >",
            Command::Next(List::Light),
            count > 1,
        );
        self.control(
            [311.0, 31.0, 74.0],
            "Add source",
            Command::Add(List::Light),
            allowed && count < MAX_PROP_LIGHTS,
        );
        self.control(
            [390.0, 31.0, 74.0],
            "Remove",
            Command::Remove(List::Light),
            count > 0,
        );
        if !allowed {
            self.warning(60.0, "Attached lights need a stationary owner. Movable props and extractor hoods cannot own sources.");
        } else if count == 0 {
            self.note(60.0, "Add a point, panel or line light. Offsets and angles follow the prop's local axes.");
            self.note(
                76.0,
                "Use a Light component and Circuits to link power across fixed owners.",
            );
        }
        count > 0
    }

    pub(super) fn lights(&mut self) {
        if !self.sources() {
            return;
        }
        let Ok(light) = self.draft.light() else {
            return;
        };
        for (x, kind, label) in [
            (110.0, LightShapeKind::Point, "Point"),
            (230.0, LightShapeKind::Rect, "Rectangle"),
            (350.0, LightShapeKind::Line, "Line"),
        ] {
            self.choice(
                [x, 57.0, 114.0],
                label,
                Command::LightShape(kind),
                kind == light.shape,
                true,
            );
        }
        self.triplet(
            83.0,
            ["Offset X (m)", "Offset Y (m)", "Offset Z (m)"],
            Field::LightOffset,
        );
        self.field(
            [110.0, 118.0, 114.0],
            "Local yaw (degrees)",
            Field::LightAngle,
        );
        match light.shape {
            LightShapeKind::Point => {}
            LightShapeKind::Rect => {
                self.field([230.0, 118.0, 114.0], "Half width (m)", Field::HalfWidth);
                self.field([350.0, 118.0, 114.0], "Half depth (m)", Field::HalfDepth);
            }
            LightShapeKind::Line => {
                self.field([230.0, 118.0, 114.0], "Length (m)", Field::LightLength);
            }
        }
        self.note(
            157.0,
            "The owner's uniform scale applies to the offset and emitting surface.",
        );
        self.note(
            173.0,
            "Choose Light details to set colour, power, falloff and water caustics.",
        );
        if self.draft.properties.lights.len() == MAX_PROP_LIGHTS {
            self.note(189.0, "This model is at the limit of 16 attached sources.");
        }
    }

    pub(super) fn light_details(&mut self) {
        if !self.sources() {
            return;
        }
        let Ok(light) = self.draft.light() else {
            return;
        };
        self.toggle(
            [110.0, 57.0, 114.0],
            "Enabled",
            Flag::LightPower,
            light.enabled,
            true,
        );
        let caustics = match light.caustics {
            None => "Caustics  Default",
            Some(true) => "Caustics  On",
            Some(false) => "Caustics  Off",
        };
        self.choice(
            [230.0, 57.0, 114.0],
            caustics,
            Command::Toggle(Flag::Caustics),
            light.caustics == Some(true),
            true,
        );
        let curve = match light.falloff {
            None => "Default",
            Some(LightFalloff::Smooth) => "Smooth",
            Some(LightFalloff::Linear) => "Linear",
            Some(LightFalloff::Constant) => "Constant",
        };
        self.control(
            [350.0, 57.0, 114.0],
            &format!("Falloff  {curve}"),
            Command::Falloff,
            true,
        );
        self.triplet(
            83.0,
            ["Red  0 to 1", "Green  0 to 1", "Blue  0 to 1"],
            Field::LightColor,
        );
        self.field([110.0, 118.0, 114.0], "Intensity", Field::Intensity);
        self.field([230.0, 118.0, 114.0], "Range (m)", Field::Range);
        self.control(
            [350.0, 127.0, 114.0],
            "Default colour",
            Command::ColorDefault,
            light.color.is_some(),
        );
        let [r, g, b] = light.emitted_color().to_array();
        ui::rect(self.v, [110.0, 155.0, 28.0, 12.0], [r, g, b, 1.0]);
        ui::text_px(
            self.v,
            &format!(
                "Effective strength  {}     Range  {} m",
                light.intensity(),
                light.range()
            ),
            145.0,
            158.0,
            ACCENT,
            316.0,
        );
        self.note(
            178.0,
            "Clear intensity or range for defaults. Switch groups need matching power states.",
        );
        self.note(
            192.0,
            "Real-time lighting uses the selected source. Check the scene in Authored view.",
        );
    }
}
