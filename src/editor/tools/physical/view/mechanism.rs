//! The runtime moves the collision boxes with the chosen model nodes.
use super::{Command, Field, Sheet, ui};
use crate::editor::tools::physical::Mechanism as M;

impl Sheet<'_, '_> {
    fn switch(&mut self, x: f32, label: &str, command: M, on: bool) {
        self.choice(
            [x, 31.0, 114.0],
            &format!("{label}  {}", if on { "On" } else { "Off" }),
            Command::Mechanism(command),
            on,
            true,
        );
    }

    fn rig_choice(
        &mut self,
        y: f32,
        label: &str,
        name: &str,
        command: fn(bool) -> M,
        available: bool,
    ) {
        self.control(
            [110.0, y, 24.0],
            "<",
            Command::Mechanism(command(false)),
            available,
        );
        self.control(
            [440.0, y, 24.0],
            ">",
            Command::Mechanism(command(true)),
            available,
        );
        ui::text_px(
            self.v,
            &format!("{label}   {name}"),
            140.0,
            y + 4.0,
            ui::INK,
            295.0,
        );
    }

    fn panel_power(&mut self, initially_on: bool) {
        let draft = self.draft;
        if let Some((name, powered)) = &draft.panel_circuit {
            self.note(
                38.0,
                &format!(
                    "Circuit {name} starts {}",
                    if *powered { "on" } else { "off" }
                ),
            );
            self.note(
                55.0,
                "The wired lever follows the initial power of this circuit.",
            );
            self.note(
                71.0,
                "Change the linked fixtures in Lighting or disconnect the panel.",
            );
        } else {
            self.switch(110.0, "Starts powered", M::Power, initially_on);
            self.note(
                62.0,
                "Unwired panel. The lever starts in the position above.",
            );
            self.note(
                78.0,
                "Connect the panel in Lighting to follow a circuit instead.",
            );
        }
    }

    pub(super) fn mechanism(&mut self) {
        let draft = self.draft;
        if let Some(panel) = draft.properties.electrical_panel {
            self.panel_power(panel.initially_on);
            return;
        }
        let Some(door) = &draft.properties.animated_door else {
            return;
        };
        let Ok(shape) = draft.contact() else {
            return;
        };
        let rig = draft.model.asset.as_deref().map(|asset| &asset.model);
        self.switch(110.0, "Starts open", M::Open, door.initial_open);
        self.switch(230.0, "Locked", M::Lock, door.locked);
        self.switch(350.0, "Grounding", M::Grounding, shape.grounding);
        self.rig_choice(
            51.0,
            "Clip",
            &door.clip,
            M::Clip,
            rig.is_some_and(|model| !model.animations.is_empty()),
        );
        let count = door.contacts.len();
        for (x, right, label) in [(110.0, false, "<"), (228.0, true, ">")] {
            self.control(
                [x, 71.0, 24.0],
                label,
                Command::Mechanism(M::Contact(right)),
                count > 1,
            );
        }
        ui::text_px(
            self.v,
            &format!("Box {} / {count}", draft.contact_index.saturating_add(1)),
            140.0,
            75.0,
            ui::INK,
            85.0,
        );
        self.control(
            [258.0, 71.0, 102.0],
            "Duplicate box",
            Command::Mechanism(M::Duplicate),
            count < M::BOX_LIMIT,
        );
        self.control(
            [364.0, 71.0, 100.0],
            "Remove box",
            Command::Mechanism(M::Remove),
            count > 1,
        );
        self.rig_choice(
            91.0,
            "Node",
            &shape.node,
            M::Node,
            rig.is_some_and(|model| !model.nodes.is_empty()),
        );
        self.triplet(
            112.0,
            ["Centre X (m)", "Centre Y (m)", "Centre Z (m)"],
            Field::ContactCenter,
        );
        self.triplet(
            143.0,
            ["Width X (m)", "Height Y (m)", "Depth Z (m)"],
            Field::ContactSize,
        );
        if rig.is_some() {
            self.note(
                176.0,
                "Each box follows its node. Centre and full size use local metres.",
            );
            self.note(
                189.0,
                "Grounding affects floor contact. Lock blocks opening but allows closing.",
            );
        } else {
            self.warning(
                176.0,
                "Wait for this model to load, then reopen the mechanism to choose a clip or node.",
            );
        }
    }
}
