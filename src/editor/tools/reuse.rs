//! Reusable room authoring uses the same source, preview and history as hand edits.
mod details;
mod members;
mod prefabs;
mod styles;
mod variation;

use crate::editor::{
    App,
    actions::Popup,
    document::{Document, EditRevision, ObjectId, PreparedEdit, objects},
    ui::{self, Action, Hit, Paint},
};
use crate::engine::level::{LevelDef, RoomDef};
use members::room_indices;
use sdl3::{
    event::Event,
    keyboard::{Keycode, Mod},
};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Command {
    Open,
    Tab(usize),
    Field(usize),
    Source,
    SourceBack,
    StyleChoice,
    DetailPreset,
    Details,
    DetailsApply,
    Linked,
    Protect,
    Category(usize),
    Capture,
    Stamp,
    Update,
    Detach,
    Style,
    Vary,
    Reset,
    Rebase,
    Apply,
    Edit,
}

pub(in crate::editor) struct Draft {
    expected: EditRevision,
    sources: Vec<String>,
    instance: Option<String>,
    error: Option<String>,
    selected: Option<ObjectId>,
    tab: usize,
    fields: [String; 14],
    active: Option<usize>,
    source: usize,
    linked: bool,
    protect: bool,
    categories: [bool; 5],
    operation: Option<Command>,
    candidate: Option<PreparedEdit>,
    summary: String,
    pending_selection: Option<ObjectId>,
}

pub(in crate::editor) const FIELDS: [(&str, &str); 14] = [
    ("source-name", "Source name / capture"),
    ("destination-x", "Destination minimum X (m)"),
    ("destination-z", "Destination minimum Z (m)"),
    ("style", "Room style"),
    ("seed", "Seed / same baseline = same result"),
    ("yaw", "Yaw variation 0..180 (degrees)"),
    ("scale", "Uniform scale +/- fraction / 0..0.5"),
    ("sink", "Maximum sinking 0..0.25 (m)"),
    ("detail-density", "Density / coverage 0..1"),
    ("detail-intensity", "Intensity / opacity 0..1"),
    ("detail-scale", "Scale / 0.25..3"),
    ("detail-variation", "Size / position variation 0..1"),
    ("detail-seed", "Seed / deterministic"),
    ("detail-preset", "Detail preset"),
];

impl Draft {
    pub(in crate::editor) const fn previewing(&self) -> bool {
        self.candidate.is_some()
    }
    pub(in crate::editor) fn diagnostic(&self) -> Option<(&str, Option<usize>)> {
        Some((self.error.as_deref()?, self.active))
    }

    pub(in crate::editor) fn unavailable(&self, command: Command) -> Option<&'static str> {
        match command {
            Command::Source | Command::SourceBack if self.sources.len() < 2 => {
                Some("Capture at least two named sources to switch between them.")
            }
            Command::Stamp if self.sources.is_empty() => Some("Capture a room first."),
            Command::Update | Command::Detach if self.instance.is_none() => {
                Some("Select a member of a linked stamp first.")
            }
            Command::Capture | Command::Style
                if !matches!(self.selected, Some(ObjectId::Room(_))) =>
            {
                Some("Select a room in the scene and reopen Reuse tools.")
            }
            Command::Style if !self.categories.contains(&true) => {
                Some("Choose at least one style category.")
            }
            Command::Vary | Command::Reset | Command::Rebase
                if !matches!(self.selected, Some(ObjectId::Room(_) | ObjectId::Prop(_))) =>
            {
                Some("Select a room or fixed prop first.")
            }
            Command::Details | Command::DetailsApply
                if matches!(self.selected, Some(ObjectId::WallSegment(_))) =>
            {
                Some("Wall decals require a rectangular wall. Choose that wall or a floor.")
            }
            Command::Details | Command::DetailsApply
                if !matches!(
                    self.selected,
                    Some(
                        ObjectId::Room(_)
                            | ObjectId::Wall(_)
                            | ObjectId::Door(_)
                            | ObjectId::Prop(_)
                            | ObjectId::Decal(_)
                            | ObjectId::FloorRegion(_)
                    )
                ) =>
            {
                Some("Select a room floor, wall, door, vent or existing detail first.")
            }
            Command::Apply if self.candidate.is_none() => {
                Some("Preview this operation before Apply.")
            }
            Command::Open
            | Command::Tab(_)
            | Command::Field(_)
            | Command::Source
            | Command::SourceBack
            | Command::StyleChoice
            | Command::DetailPreset
            | Command::Linked
            | Command::Protect
            | Command::Category(_)
            | Command::Edit
            | Command::Details
            | Command::DetailsApply
            | Command::Capture
            | Command::Stamp
            | Command::Update
            | Command::Detach
            | Command::Style
            | Command::Vary
            | Command::Reset
            | Command::Rebase
            | Command::Apply => None,
        }
    }

    fn button(
        &self,
        v: &mut Paint<'_>,
        hits: &mut Vec<Hit>,
        bounds: [f32; 4],
        label: &str,
        command: Command,
    ) {
        ui::button(
            v,
            hits,
            bounds,
            label,
            Action::Reuse(command),
            self.unavailable(command).is_none(),
        );
    }

    fn invalid_field(&self, command: Command) -> Option<usize> {
        let fields = match command {
            Command::Capture => 0..1,
            Command::Stamp => 1..3,
            Command::Vary => 4..8,
            Command::Details | Command::DetailsApply => 8..13,
            Command::Open
            | Command::Tab(_)
            | Command::Field(_)
            | Command::Source
            | Command::SourceBack
            | Command::StyleChoice
            | Command::DetailPreset
            | Command::Linked
            | Command::Protect
            | Command::Category(_)
            | Command::Edit
            | Command::Update
            | Command::Detach
            | Command::Style
            | Command::Reset
            | Command::Rebase
            | Command::Apply => return None,
        };
        fields.into_iter().find(|&i| {
            let Some(value) = self.fields.get(i) else {
                return true;
            };
            match i {
                0 => prefabs::validate_name(value).is_err(),
                4 | 12 => value.parse::<u64>().is_err(),
                _ => self.number(i).is_err(),
            }
        })
    }

    pub(in crate::editor) fn field_info(&self, index: usize) -> Option<ui::FieldInfo> {
        let (_, label) = *FIELDS.get(index)?;
        let role = if index == 0 { "text" } else { "number" };
        Some(ui::FieldInfo::new(label, role, self.fields.get(index)?))
    }
    fn new(doc: &Document, selected: Option<ObjectId>) -> Self {
        let destination = match selected {
            Some(ObjectId::Room(i)) => doc.level().rooms.get(i).map(|r| [r.x + r.width + 2.0, r.z]),
            _ => None,
        }
        .unwrap_or([12.0, 0.0]);
        Self {
            expected: doc.revision(),
            sources: prefabs::names(doc.raw()),
            instance: selected
                .and_then(|id| prefabs::instance_id(doc, id))
                .map(str::to_owned),
            error: None,
            selected,
            tab: 0,
            fields: [
                "room_kit".into(),
                destination[0].to_string(),
                destination[1].to_string(),
                "0".into(),
                "12345".into(),
                "10".into(),
                "0.1".into(),
                "0.03".into(),
                "0.7".into(),
                "0.35".into(),
                "1".into(),
                "0.2".into(),
                "12345".into(),
                "0".into(),
            ],
            active: None,
            source: 0,
            linked: true,
            protect: true,
            categories: [true; 5],
            operation: None,
            candidate: None,
            pending_selection: None,
            summary: "Select a room for capture/styles, a room or prop for variation.".into(),
        }
    }
    fn number(&self, index: usize) -> Result<f32, String> {
        let n = self
            .fields
            .get(index)
            .ok_or("Missing field")?
            .parse::<f32>()
            .map_err(|_error| "Enter a finite number")?;
        let range = match index {
            5 => 0.0..=180.0,
            6 => 0.0..=0.5,
            7 => 0.0..=0.25,
            8 | 9 | 11 => 0.0..=1.0,
            10 => 0.25..=3.0,
            _ => -10_000.0..=10_000.0,
        };
        if !range.contains(&n) {
            return Err(format!(
                "Enter a number between {} and {}.",
                range.start(),
                range.end()
            ));
        }
        Ok(n)
    }
    fn detail_parameters(&self) -> Result<details::Parameters, String> {
        Ok(details::Parameters {
            preset: self
                .fields
                .get(13)
                .ok_or("Preset")?
                .parse()
                .map_err(|_error| "Preset must be 0..3")?,
            density: self.number(8)?,
            intensity: self.number(9)?,
            scale: self.number(10)?,
            variation: self.number(11)?,
            seed: self
                .fields
                .get(12)
                .ok_or("Seed")?
                .parse()
                .map_err(|_error| "Seed must be an unsigned 64-bit whole number")?,
        })
    }
    fn load_detail_parameters(&mut self, doc: &Document) {
        if let Some(parameters) = self
            .selected
            .and_then(|selected| details::saved(doc, selected))
        {
            for (index, value) in [
                (8, parameters.density.to_string()),
                (9, parameters.intensity.to_string()),
                (10, parameters.scale.to_string()),
                (11, parameters.variation.to_string()),
                (12, parameters.seed.to_string()),
                (13, parameters.preset.to_string()),
            ] {
                if let Some(field) = self.fields.get_mut(index) {
                    *field = value;
                }
            }
        }
    }
    fn room(&self) -> Result<usize, String> {
        match self.selected {
            Some(ObjectId::Room(i)) => Ok(i),
            _ => Err("Select one room in the scene, then reopen Reuse tools".into()),
        }
    }
    fn candidate(
        &self,
        doc: &Document,
        operation: Command,
        catalog: &crate::engine::assets::AssetCatalog,
    ) -> Result<(Value, String, Option<ObjectId>), String> {
        if doc.revision() != self.expected {
            return Err(
                "Scene changed; close and reopen Reuse tools. Pending values were not applied."
                    .into(),
            );
        }
        match operation {
            Command::Details => details::candidate(
                doc,
                self.selected.ok_or("Select a room, wall, door or vent")?,
                self.detail_parameters()?,
                catalog,
            ),
            Command::Capture => prefabs::capture(
                doc,
                self.room()?,
                self.fields.first().ok_or("Enter a source name")?,
            ),
            Command::Stamp => {
                let name = self
                    .sources
                    .get(self.source)
                    .ok_or("Capture a room source first")?;
                prefabs::stamp(doc, name, [self.number(1)?, self.number(2)?], self.linked)
            }
            Command::Update => prefabs::update(
                doc,
                self.selected.ok_or("Select any member of a linked stamp")?,
            ),
            Command::Detach => prefabs::detach(
                doc,
                self.selected.ok_or("Select any member of a linked stamp")?,
            ),
            Command::Style => styles::candidate(
                doc,
                self.room()?,
                self.fields
                    .get(3)
                    .ok_or("Choose a style")?
                    .parse::<usize>()
                    .map_err(|_error| "Style index must be 0, 1 or 2")?,
                self.categories,
                catalog,
            ),
            Command::Rebase => {
                variation::forget(doc, self.selected.ok_or("Select a room or fixed prop")?)
            }
            Command::Reset => variation::candidate(
                doc,
                self.selected.ok_or("Select a room or fixed prop")?,
                0,
                [0.0; 3],
                false,
                true,
            ),
            Command::Vary => variation::candidate(
                doc,
                self.selected.ok_or("Select a room or fixed prop first")?,
                self.fields
                    .get(4)
                    .ok_or("Seed")?
                    .parse::<u64>()
                    .map_err(|_error| "Seed must be a whole unsigned 64-bit number")?,
                [self.number(5)?, self.number(6)?, self.number(7)?],
                self.protect,
                false,
            ),
            Command::Open
            | Command::Tab(_)
            | Command::Field(_)
            | Command::Source
            | Command::SourceBack
            | Command::StyleChoice
            | Command::DetailPreset
            | Command::DetailsApply
            | Command::Linked
            | Command::Protect
            | Command::Category(_)
            | Command::Apply
            | Command::Edit => Err("Choose an operation to preview".into()),
        }
    }
}

pub(in crate::editor) fn array<'a>(raw: &'a Value, key: &str) -> &'a [Value] {
    raw.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}
pub(in crate::editor) fn number(raw: &Value, key: &str, fallback: f32) -> f32 {
    raw.get(key)
        .and_then(|n| serde_json::from_value::<f32>(n.clone()).ok())
        .unwrap_or(fallback)
}
pub(in crate::editor) fn inside(room: &RoomDef, x: f32, z: f32) -> bool {
    x >= room.x - 0.001
        && z >= room.z - 0.001
        && x <= room.x + room.width + 0.001
        && z <= room.z + room.depth + 0.001
}
impl App {
    pub(in crate::editor) fn reuse_action(&mut self, action: Action) -> Result<bool, String> {
        let Action::Reuse(command) = action else {
            return Ok(false);
        };
        if command == Command::Open {
            let doc = self.document.as_ref().ok_or("Open a project first")?;
            self.popup = Some(Popup::Reuse(Box::new(Draft::new(doc, self.selected))));
            return Ok(true);
        }
        let Some(Popup::Reuse(mut draft)) = self.popup.take() else {
            return Err("Open Reuse tools first".into());
        };
        draft.error = None;
        let result = self.reuse_command(&mut draft, command);
        if let Err(message) = &result {
            draft.active = draft.invalid_field(command);
            draft.error = Some(message.clone());
        }
        self.popup = Some(Popup::Reuse(draft));
        result?;
        Ok(true)
    }
    fn reuse_command(&mut self, draft: &mut Draft, command: Command) -> Result<(), String> {
        draft.active = None;
        if let Some(reason) = draft.unavailable(command) {
            return Err(reason.into());
        }
        if command == Command::DetailsApply {
            self.preview_reuse(draft, Command::Details)?;
            return self.commit_reuse(draft);
        }
        if command == Command::Apply {
            return self.commit_reuse(draft);
        }

        if draft.candidate.is_some() {
            if let Some(doc) = &self.document {
                self.viewport.rebuild(doc.level());
            }
            draft.candidate = None;
        }
        match command {
            Command::Tab(tab) => {
                draft.tab = tab.min(3);
                draft.operation = None;
                if draft.tab == 3
                    && let Some(doc) = &self.document
                {
                    draft.load_detail_parameters(doc);
                }
            }
            Command::Field(i) => draft.active = Some(i),
            Command::Source | Command::SourceBack => {
                let count = draft.sources.len();
                draft.source = if command == Command::Source {
                    draft
                        .source
                        .saturating_add(1)
                        .checked_rem(count.max(1))
                        .unwrap_or(0)
                } else {
                    draft
                        .source
                        .checked_sub(1)
                        .unwrap_or_else(|| count.saturating_sub(1))
                };
                if let Some(name) = draft.sources.get(draft.source)
                    && let Some(field) = draft.fields.first_mut()
                {
                    field.clone_from(name);
                }
            }
            Command::StyleChoice => {
                if let Some(field) = draft.fields.get_mut(3) {
                    let current = field.parse::<usize>().unwrap_or(0);
                    *field = (current.saturating_add(1) % 3).to_string();
                }
            }
            Command::DetailPreset => {
                if let Some(field) = draft.fields.get_mut(13) {
                    *field =
                        (field.parse::<usize>().unwrap_or(0).saturating_add(1) % 4).to_string();
                }
            }
            Command::Linked => draft.linked = !draft.linked,
            Command::Protect => draft.protect = !draft.protect,
            Command::Category(i) => {
                if let Some(value) = draft.categories.get_mut(i) {
                    *value = !*value;
                }
            }
            Command::Details
            | Command::Capture
            | Command::Stamp
            | Command::Update
            | Command::Detach
            | Command::Style
            | Command::Vary
            | Command::Reset
            | Command::Rebase => {
                self.preview_reuse(draft, command)?;
            }
            Command::Open | Command::Apply | Command::Edit | Command::DetailsApply => {}
        }
        Ok(())
    }
    fn commit_reuse(&mut self, draft: &mut Draft) -> Result<(), String> {
        let candidate = draft.candidate.take().ok_or("Preview first")?;
        let result = self.check_focused_edit(candidate.raw()).and_then(|()| {
            let doc = self.document.as_mut().ok_or("Open a project first")?;
            doc.commit_candidate(candidate)
        });
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        if result.is_err() || draft.expected == doc.revision() {
            self.viewport.rebuild(doc.level());
            draft.pending_selection = None;
            result?;
            self.status = format!("No changes. {}", draft.summary);
            return Ok(());
        }
        draft.expected = doc.revision();
        if draft.operation == Some(Command::Capture) {
            draft.sources = prefabs::names(doc.raw());
            if let Some(index) = draft
                .sources
                .iter()
                .position(|name| Some(name) == draft.fields.first())
            {
                draft.source = index;
            }
        }
        if let Some(id) = draft.pending_selection.take() {
            self.selected = Some(id);
        }
        draft.selected = self.selected;
        draft.instance = draft
            .selected
            .and_then(|id| prefabs::instance_id(doc, id))
            .map(str::to_owned);
        if draft.operation == Some(Command::Stamp)
            && let Some(ObjectId::Room(i)) = self.selected
            && let Some(room) = doc.level().rooms.get(i)
            && let Some(field) = draft.fields.get_mut(1)
        {
            *field = (room.x + room.width + 2.0).to_string();
        }
        self.changed();
        self.viewport.select(self.selected);
        self.status = format!("Applied in one undo step. {}", draft.summary);
        Ok(())
    }
    fn preview_reuse(&mut self, draft: &mut Draft, operation: Command) -> Result<(), String> {
        if self.compile.is_some() {
            return Err("Finish the build before using Reuse tools".into());
        }
        if self.focus.hidden.iter().any(|v| *v) || self.focus.isolated.is_some() {
            return Err("Show all layers and leave isolation before a room-wide preview".into());
        }
        let op = operation;
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let (candidate, summary, selection) = draft.candidate(doc, op, &self.catalog)?;
        self.check_focused_edit(&candidate)?;
        let prepared = doc.prepare_candidate(candidate)?;
        crate::engine::project::validate_level_assets(prepared.level(), &self.catalog)?;
        self.viewport.rebuild_draft(prepared.level());
        draft.candidate = Some(prepared);
        draft.summary = summary;
        draft.operation = Some(op);
        if matches!(op, Command::Stamp | Command::Update) {
            self.viewport.frame_next_preview();
            self.viewport.frame_all();
        }
        // Preview keeps the authored selection; commit chooses a stamped room.
        draft.pending_selection = selection;
        self.status = format!(
            "Preview • {} Apply to commit. Esc to cancel.",
            draft.summary
        );

        Ok(())
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only text entry events are consumed; ordinary modal mouse and navigation events retain their existing routing."
    )]
    pub(in crate::editor) fn reuse_event(&mut self, event: &Event) -> bool {
        let Some(Popup::Reuse(draft)) = &mut self.popup else {
            return false;
        };
        if matches!(
            event,
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                repeat: _,
                which: _,
                raw: _,
            }
        ) {
            self.close_popup();
            return true;
        }
        let Some(index) = draft.active else {
            return false;
        };
        let Some(value) = draft.fields.get_mut(index) else {
            return false;
        };
        match event {
            Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } if value.len().saturating_add(text.len()) <= 64 => {
                draft.error = None;
                value.push_str(text);
            }
            Event::KeyDown {
                keycode: Some(Keycode::A),
                keymod,
                timestamp: _,
                window_id: _,
                scancode: _,
                repeat: _,
                which: _,
                raw: _,
            } if keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD | Mod::LGUIMOD | Mod::RGUIMOD) => {
                draft.error = None;
                value.clear();
            }
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                repeat: _,
                which: _,
                raw: _,
            } => {
                draft.error = None;
                let _removed = value.pop();
            }
            Event::KeyDown {
                keycode: Some(Keycode::Return | Keycode::Tab),
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                repeat: _,
                which: _,
                raw: _,
            } => draft.active = None,
            Event::MouseButtonUp {
                timestamp: _,
                window_id: _,
                which: _,
                mouse_btn: _,
                clicks: _,
                x: _,
                y: _,
            } => return false,
            _ => {}
        }
        true
    }
}

pub(in crate::editor) fn draw(app: &App, draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    if draft.candidate.is_some() {
        ui::rect(v, [118.0, 190.0, 352.0, 48.0], [0.075, 0.11, 0.14, 1.0]);
        ui::text(
            v,
            "REUSE PREVIEW / source unchanged",
            126.0,
            194.0,
            ui::INK,
            80,
        );
        ui::text(v, &draft.summary, 126.0, 205.0, ui::MUTED, 80);
        for (x, label, action) in [
            (126.0, "Edit options", Action::Reuse(Command::Edit)),
            (238.0, "Apply", Action::Reuse(Command::Apply)),
            (350.0, "Cancel", Action::ClosePopup),
        ] {
            ui::popup_button(v, hits, [x, 219.0, 104.0, 13.0], label, action);
        }
        return;
    }
    ui::dim_window(app, v, 0.6);
    ui::rect(v, [116.0, 40.0, 354.0, 198.0], [0.075, 0.11, 0.14, 1.0]);
    ui::text(v, "REUSE / selected scope", 126.0, 46.0, ui::INK, 75);
    for (i, label) in [
        "Room prefabs",
        "Room styles",
        "Prop variation",
        "Surface details",
    ]
    .into_iter()
    .enumerate()
    {
        let x = f32::from(u16::try_from(i).unwrap_or(0)).mul_add(84.0, 126.0);
        ui::popup_button(
            v,
            hits,
            [x, 58.0, 80.0, 13.0],
            label,
            Action::Reuse(Command::Tab(i)),
        );
    }
    ui::text(
        v,
        &format!(
            "Scope: {}",
            app.document
                .as_ref()
                .and_then(|d| d.objects().iter().find(|o| Some(o.id) == draft.selected))
                .map_or("select a room or fixed prop", |o| o.label.as_str())
        ),
        126.0,
        77.0,
        ui::MUTED,
        78,
    );
    match draft.tab {
        0 => draw_prefabs(draft, v, hits),
        1 => draw_styles(draft, v, hits),
        2 => draw_variation(draft, v, hits),
        _ => draw_details(draft, v, hits),
    }
    ui::popup_button(
        v,
        hits,
        [126.0, 225.0, 328.0, 10.0],
        "Close / discard preview (Esc)",
        Action::ClosePopup,
    );
}
fn field(v: &mut Paint<'_>, hits: &mut Vec<Hit>, draft: &Draft, i: usize, y: f32) {
    let Some(&(_, label)) = FIELDS.get(i) else {
        return;
    };
    ui::text(v, label, 126.0, y + 3.0, ui::INK, 49);
    let value = draft.fields.get(i).map_or("", String::as_str);
    ui::popup_button(
        v,
        hits,
        [332.0, y, 122.0, 13.0],
        &format!("{}{value}", if draft.active == Some(i) { "> " } else { "" }),
        Action::Reuse(Command::Field(i)),
    );
}

fn draw_prefabs(draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    field(v, hits, draft, 0, 91.0);
    for (x, label, cmd) in [
        (126.0, "Capture room", Command::Capture),
        (294.0, "Update linked", Command::Update),
    ] {
        draft.button(v, hits, [x, 108.0, 160.0, 13.0], label, cmd);
    }
    let name = draft
        .sources
        .get(draft.source)
        .map_or("Capture a source first", String::as_str);
    draft.button(
        v,
        hits,
        [148.0, 125.0, 194.0, 13.0],
        &format!("Stamp source > {name}"),
        Command::Source,
    );
    draft.button(
        v,
        hits,
        [350.0, 125.0, 104.0, 13.0],
        if draft.linked {
            "Linked: on"
        } else {
            "Linked: off"
        },
        Command::Linked,
    );
    draft.button(
        v,
        hits,
        [126.0, 125.0, 18.0, 13.0],
        "<",
        Command::SourceBack,
    );
    field(v, hits, draft, 1, 143.0);
    field(v, hits, draft, 2, 160.0);
    ui::text(
        v,
        "Captures room, fitted walls, fixed props, doors and lights.",
        126.0,
        179.0,
        ui::MUTED,
        82,
    );
    ui::text(
        v,
        "Explicit updates keep field overrides and deleted members.",
        126.0,
        191.0,
        ui::MUTED,
        82,
    );
    draft.button(
        v,
        hits,
        [126.0, 205.0, 160.0, 13.0],
        "Preview stamp",
        Command::Stamp,
    );
    draft.button(
        v,
        hits,
        [294.0, 205.0, 160.0, 13.0],
        "Detach linked instance",
        Command::Detach,
    );
}

fn draw_styles(draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    draft.button(
        v,
        hits,
        [126.0, 94.0, 328.0, 13.0],
        &format!(
            "Preset > {}",
            match draft.fields.get(3).map(String::as_str) {
                Some("1") => "Worn",
                Some("2") => "Home",
                _ => "Office",
            }
        ),
        Command::StyleChoice,
    );
    for (i, label) in [
        "Walls / inside faces",
        "Floor",
        "Ceiling",
        "Existing trim",
        "Ceiling fixtures",
    ]
    .into_iter()
    .enumerate()
    {
        let y = f32::from(u16::try_from(i).unwrap_or(0)).mul_add(17.0, 113.0);
        draft.button(
            v,
            hits,
            [126.0, y, 328.0, 13.0],
            &format!(
                "[{}] {label}",
                if draft.categories.get(i).copied().unwrap_or(false) {
                    "x"
                } else {
                    " "
                }
            ),
            Command::Category(i),
        );
    }
    ui::text(
        v,
        "Geometry, openings, light power/circuits and props stay put.",
        126.0,
        199.0,
        ui::MUTED,
        82,
    );
    draft.button(
        v,
        hits,
        [126.0, 212.0, 328.0, 13.0],
        "Preview room style",
        Command::Style,
    );
}

fn draw_details(draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let preset = draft
        .fields
        .get(13)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let preset_label = [
        "Contextual / all",
        "Floor-edge grime",
        "Vent stains",
        "Subtle door wear",
    ]
    .get(preset)
    .copied()
    .unwrap_or("Choose a preset");
    draft.button(
        v,
        hits,
        [126.0, 91.0, 328.0, 13.0],
        preset_label,
        Command::DetailPreset,
    );
    for (i, y) in [
        (8, 108.0),
        (9, 125.0),
        (10, 142.0),
        (11, 159.0),
        (12, 176.0),
    ] {
        field(v, hits, draft, i, y);
    }
    ui::text(
        v,
        "Custom edits, locks and removed details are kept.",
        126.0,
        195.0,
        ui::MUTED,
        78,
    );
    draft.button(
        v,
        hits,
        [126.0, 209.0, 160.0, 13.0],
        "Preview details",
        Command::Details,
    );
    draft.button(
        v,
        hits,
        [294.0, 209.0, 160.0, 13.0],
        "Apply / regenerate",
        Command::DetailsApply,
    );
}

fn draw_variation(draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    for (i, y) in [(4, 94.0), (5, 111.0), (6, 128.0), (7, 145.0)] {
        field(v, hits, draft, i, y);
    }
    draft.button(
        v,
        hits,
        [126.0, 163.0, 328.0, 13.0],
        if draft.protect {
            "[x] Protect baseline standing clearance"
        } else {
            "[ ] Protect baseline standing clearance"
        },
        Command::Protect,
    );
    ui::text(
        v,
        "Uses real 0.4 m radius / 1.8 m hull at 0.2 m samples.",
        126.0,
        181.0,
        ui::MUTED,
        82,
    );
    ui::text(
        v,
        "Refused choices use baseline. Fixed scenery; Play review.",
        126.0,
        193.0,
        ui::MUTED,
        82,
    );
    draft.button(
        v,
        hits,
        [126.0, 209.0, 104.0, 13.0],
        "Preview variation",
        Command::Vary,
    );
    draft.button(
        v,
        hits,
        [238.0, 209.0, 104.0, 13.0],
        "Restore base",
        Command::Reset,
    );
    draft.button(
        v,
        hits,
        [350.0, 209.0, 104.0, 13.0],
        "Keep current base",
        Command::Rebase,
    );
}
