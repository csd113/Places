//! Bounded ordered cinematic authoring; playback remains the ordinary Test runtime.
mod fields;
mod sheet;
use crate::editor::document::cinematics::{value_at, value_at_mut};
use crate::editor::{
    App,
    actions::Popup,
    document::{Document, EditRevision, ObjectId},
    ui::{Action, Hit},
};
use sdl3::{event::Event, keyboard::Keycode, video::Window};
use serde_json::{Value, json};
pub(in crate::editor) use sheet::draw;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Command {
    Open,
    New,
    Sequence(usize),
    Row(usize),
    Add(u8),
    RemoveRow,
    Up,
    Down,
    Field(usize),
    CaptureStart,
    CaptureEnd,
    Owner,
    Destination,
    Once,
    Aim,
    Target,
    AimTarget,
    Easing,
    Script,
    Handler,
    Page(bool),
    ListPage(bool),
    Apply,
    Preview,
    Cancel,
    Remove,
}
pub(in crate::editor) struct Draft {
    root: PathBuf,
    level: String,
    expected: EditRevision,
    original: Option<String>,
    sequence: Value,
    owner: Option<ObjectId>,
    destination: Option<String>,
    once: bool,
    row: usize,
    page: usize,
    list_page: usize,
    edit: Option<(String, String)>,
}
impl Draft {
    fn new(
        doc: &Document,
        source_sequence: Option<Value>,
        selected_owner: Option<ObjectId>,
        pose: crate::game::session::spawn::Pose,
    ) -> Self {
        let original = source_sequence
            .as_ref()
            .and_then(|v| value_at(v, "/id").as_str())
            .map(str::to_owned);
        let mut number = 1_usize;
        while value_at(doc.raw(), "/sequences")
            .as_array()
            .is_some_and(|v| {
                v.iter().any(|s| {
                    value_at(s, "/id").as_str() == Some(format!("cinematic_{number}").as_str())
                })
            })
        {
            number = number.saturating_add(1);
        }
        let sequence = source_sequence.unwrap_or_else(|| json!({"id":format!("cinematic_{number}"),"looped":false,"cinematic":{"start":pose_value(pose)},"steps":[camera(0_u8,pose)]}));
        let meta = value_at(&sequence, "/editor_cinematic");
        let new_owner = selected_owner.filter(|_| original.is_none());
        let owner = value_at(meta, "/owner")
            .as_str()
            .and_then(|id| {
                doc.objects().iter().map(|o| o.id).find(|owner| {
                    doc.cinematic_controller(*owner)
                        .is_some_and(|(name, _)| name == id)
                })
            })
            .or(new_owner);
        Self {
            root: doc.root().into(),
            level: doc.level_id().into(),
            expected: doc.revision(),
            original,
            owner,
            destination: value_at(meta, "/destination").as_str().map(str::to_owned),
            once: value_at(meta, "/once").as_bool().unwrap_or(true),
            sequence,
            row: 0,
            page: 0,
            list_page: 0,
            edit: None,
        }
    }
}
fn set_aim(row: &mut Value, replacement: Value) -> Result<(), String> {
    let aim = row
        .as_object_mut()
        .ok_or("Invalid camera step")?
        .entry("aim")
        .or_insert_with(|| json!({"kind":"keep"}));
    fields::set(
        aim,
        replacement,
        &["kind", "yaw_degrees", "pitch_degrees", "target"],
    )
}

fn cycle_target(target: &mut Value, doc: &Document) -> Result<(), String> {
    let level = doc.level();
    let mut choices = level
        .prop_instance_ids()
        .into_iter()
        .chain(level.door_instance_ids())
        .chain(level.light_ids())
        .chain(level.volume_instance_ids())
        .chain(level.spawn_point_instance_ids())
        .chain(level.sound_emitters.iter().map(|sound| sound.id.clone()));
    let previous = value_at(target, "/id").as_str();
    if let Some(current) = previous {
        let _found = choices.find(|choice| choice == current);
    }
    let replacement = if let Some(next) = choices.next() {
        json!({"kind":"entity","id":next})
    } else if previous.is_some() {
        json!({"kind":"point","position":[0_i32,0_i32,0_i32]})
    } else {
        return Err(
            "Place a prop, light or other entity first, or edit the point coordinates.".into(),
        );
    };
    let remove: &[&str] = if replacement.get("id").is_some() {
        &["position"]
    } else {
        &["offset", "id"]
    };
    fields::set(target, replacement, remove)
}

fn pose_value(p: crate::game::session::spawn::Pose) -> Value {
    json!({"position":p.eye.to_array(),"yaw_degrees":p.yaw.to_degrees(),"pitch_degrees":p.pitch.to_degrees()})
}
fn camera(kind: u8, p: crate::game::session::spawn::Pose) -> Value {
    let target = json!({"kind":"point","position":(glam::Vec3::new(p.eye.x, p.eye.y, p.eye.z + 3.0)).to_array()});
    let motion = match kind {
        1 => json!({"kind":"follow","target":target,"offset":[0_i32,0_i32,-3_i32]}),
        2 => {
            json!({"kind":"orbit","target":target,"radius":3_i32,"height":0_i32,"start_degrees":0_i32,"sweep_degrees":90_i32})
        }
        _ => json!({"kind":"move","position":p.eye.to_array(),"easing":"smooth"}),
    };
    json!({"step":"camera","seconds":3_i32,"motion":motion,"aim":{"kind":"keep"}})
}
impl App {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Draft commands are dispatched to focused handlers below."
    )]
    pub(in crate::editor) fn cinematic_action(&mut self, action: Action) -> Result<bool, String> {
        let Action::Cinematic(command) = action else {
            return Ok(false);
        };
        let pose = self.viewport.play_camera()?;
        if matches!(command, Command::Apply | Command::Preview)
            && let Some(owner) = self.cinematics.as_ref().and_then(|d| d.owner)
            && (!self.editable(owner)
                || self
                    .document
                    .as_ref()
                    .is_some_and(|doc| !self.focus.included(doc.level(), owner)))
        {
            return Err("Show and unlock the controller before editing".into());
        }
        if self.cinematic_open(command, pose)? {
            return Ok(true);
        }
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        let draft = self.cinematics.as_mut().ok_or("Open Cinematics first")?;
        if draft.root != doc.root() || draft.level != doc.level_id() {
            return Err("Cinematic belongs to another level; reopen it".into());
        }
        if command != Command::Cancel {
            draft.finish()?;
        }
        match command {
            Command::Open | Command::New | Command::Sequence(_) => {}
            Command::Cancel => {
                self.cinematics = None;
                self.popup = None;
                self.status = "Cinematic draft canceled; saved scene unchanged.".into();
            }
            Command::Preview | Command::Apply => {
                let candidate = doc.prepare_cinematic(
                    draft.expected,
                    draft.original.as_deref(),
                    &draft.sequence,
                    draft.owner,
                    draft.destination.as_deref(),
                    draft.once,
                )?;
                if command == Command::Preview {
                    crate::engine::loader::validate_live_level_assets(candidate.level())?;
                    self.status = "Camera cues, event links and source exports checked. Apply then Test Map to play.".into();
                    return Ok(true);
                }
                doc.commit_candidate(candidate)?;
                if draft.expected == doc.revision() {
                    self.status = "No cinematic changes.".into();
                    return Ok(true);
                }
                draft.expected = doc.revision();
                draft.original = value_at(&draft.sequence, "/id").as_str().map(str::to_owned);
                if let Some(record) =
                    value_at(doc.raw(), "/sequences")
                        .as_array()
                        .and_then(|rows| {
                            rows.iter().find(|row| {
                                value_at(row, "/id").as_str() == draft.original.as_deref()
                            })
                        })
                {
                    draft.sequence.clone_from(record);
                }
                self.changed();
                self.status = "Cinematic applied. Use Test Map to play it.".into();
            }
            Command::Remove => {
                doc.remove_cinematic(
                    draft.expected,
                    draft
                        .original
                        .as_deref()
                        .ok_or("Unsaved draft; close to discard")?,
                )?;
                self.cinematics = None;
                self.popup = None;
                self.changed();
            }
            _ => {
                let _handled = Draft::navigation(draft, command, doc)?
                    || Draft::camera_capture(draft, command, pose)?
                    || Draft::rows(draft, command, pose)?
                    || Draft::controller(draft, command, doc)?
                    || Draft::camera_options(draft, command, doc)?
                    || Draft::scripts(draft, command, doc)?;
            }
        }
        Ok(true)
    }
    fn cinematic_open(
        &mut self,
        command: Command,
        pose: crate::game::session::spawn::Pose,
    ) -> Result<bool, String> {
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        if command == Command::Open
            && self
                .cinematics
                .as_ref()
                .is_some_and(|d| d.root == doc.root() && d.level == doc.level_id())
        {
            self.popup = Some(Popup::Cinematics);
            return Ok(true);
        }
        if matches!(command, Command::Open | Command::New | Command::Sequence(_)) {
            let sequence = if let Command::Sequence(index) = command {
                Some(
                    value_at(doc.raw(), "/sequences")
                        .get(index)
                        .filter(|v| !value_at(v, "/cinematic").is_null())
                        .ok_or("Cinematic no longer exists")?
                        .clone(),
                )
            } else {
                None
            };
            self.cinematics = Some(Draft::new(
                doc,
                sequence,
                self.selected
                    .filter(|id| doc.cinematic_controller(*id).is_some()),
                pose,
            ));
            self.popup = Some(Popup::Cinematics);
            return Ok(true);
        }
        Ok(false)
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Only cinematic text-field events are consumed here."
    )]
    pub(in crate::editor) fn cinematic_event(
        &mut self,
        event: &Event,
        _window: &Window,
        _hits: &[Hit],
    ) -> bool {
        if !matches!(self.popup, Some(Popup::Cinematics)) {
            return false;
        }
        let Some(draft) = &mut self.cinematics else {
            return false;
        };
        let Some((_, text)) = &mut draft.edit else {
            return false;
        };
        match event {
            Event::TextInput { text: input, .. } => {
                if text.len().saturating_add(input.len()) <= 256 {
                    text.push_str(input);
                }
            }
            Event::KeyDown {
                keycode: Some(Keycode::A),
                keymod,
                ..
            } if crate::editor::input::command(*keymod) => text.clear(),
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                ..
            } => {
                let _last = text.pop();
            }
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                ..
            } => draft.edit = None,
            Event::KeyDown {
                keycode: Some(Keycode::Return | Keycode::Tab),
                ..
            } => {
                if let Err(error) = draft.finish() {
                    self.status = error;
                } else if matches!(
                    event,
                    Event::KeyDown {
                        keycode: Some(Keycode::Tab),
                        ..
                    }
                ) {
                    return false;
                }
            }
            Event::MouseButtonUp { .. } => return false,
            _ => {}
        }
        true
    }
}

impl Draft {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "This focused handler consumes only its own cinematic commands."
    )]
    fn navigation(draft: &mut Self, command: Command, doc: &Document) -> Result<bool, String> {
        match command {
            Command::ListPage(forward) => {
                let count = value_at(doc.raw(), "/sequences")
                    .as_array()
                    .map_or(0, |rows| {
                        rows.iter()
                            .filter(|row| !value_at(row, "/cinematic").is_null())
                            .count()
                    });
                draft.list_page = if forward {
                    draft
                        .list_page
                        .saturating_add(1)
                        .min(count.saturating_sub(1) / 6)
                } else {
                    draft.list_page.saturating_sub(1)
                };
            }
            Command::Row(row) => {
                draft.row = row;
                draft.page = 0;
            }
            Command::Field(index) => {
                let (path, value) = draft.fields().get(index).cloned().ok_or("Field expired")?;
                draft.edit = Some((path, value));
            }
            Command::Page(forward) => {
                draft.page = if forward {
                    draft
                        .page
                        .saturating_add(1)
                        .min(draft.fields().len().saturating_sub(1) / 7)
                } else {
                    draft.page.saturating_sub(1)
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "This focused handler consumes only its own cinematic commands."
    )]
    fn camera_capture(
        draft: &mut Self,
        command: Command,
        pose: crate::game::session::spawn::Pose,
    ) -> Result<bool, String> {
        match command {
            Command::CaptureStart => {
                fields::set(
                    value_at_mut(&mut draft.sequence, "/cinematic/start")?,
                    pose_value(pose),
                    &[],
                )?;
            }
            Command::CaptureEnd => {
                let row = value_at_mut(&mut draft.sequence, &format!("/steps/{}", draft.row))?;
                if value_at(row, "/motion/kind") != "move" {
                    return Err("Capture endpoint is for Move rows; use world-axis offsets for Follow/Orbit".into());
                }
                *value_at_mut(row, "/motion/position")? = json!(pose.eye.to_array());
                set_aim(
                    row,
                    json!({"kind":"angles","yaw_degrees":pose.yaw.to_degrees(),"pitch_degrees":pose.pitch.to_degrees()}),
                )?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "This focused handler consumes only its own cinematic commands."
    )]
    fn rows(
        draft: &mut Self,
        command: Command,
        pose: crate::game::session::spawn::Pose,
    ) -> Result<bool, String> {
        match command {
            Command::Add(kind) => {
                let step = match kind {
                    3 => json!({"step":"wait","seconds":1_i32}),
                    4 => {
                        json!({"step":"action","action":{"action":"run_script","script":"","handler":""}})
                    }
                    _ => camera(kind, pose),
                };
                let rows = value_at_mut(&mut draft.sequence, "/steps")?
                    .as_array_mut()
                    .ok_or("Invalid steps")?;
                if rows.len() >= 128 {
                    return Err("At most 128 steps".into());
                }
                rows.push(step);
                draft.row = rows.len().saturating_sub(1);
                draft.page = 0;
            }
            Command::RemoveRow | Command::Up | Command::Down => {
                let rows = value_at_mut(&mut draft.sequence, "/steps")?
                    .as_array_mut()
                    .ok_or("Invalid steps")?;
                if draft.row >= rows.len() {
                    return Err("Select a step".into());
                }
                if command == Command::RemoveRow {
                    if rows.len() == 1 {
                        return Err(
                            "Keep at least one step; add a replacement before removing this row"
                                .into(),
                        );
                    }
                    drop(rows.remove(draft.row));
                    draft.row = draft.row.min(rows.len().saturating_sub(1));
                } else {
                    let other = if command == Command::Up {
                        draft.row.saturating_sub(1)
                    } else {
                        draft
                            .row
                            .saturating_add(1)
                            .min(rows.len().saturating_sub(1))
                    };
                    rows.swap(draft.row, other);
                    draft.row = other;
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "This focused handler consumes only its own cinematic commands."
    )]
    fn controller(draft: &mut Self, command: Command, doc: &Document) -> Result<bool, String> {
        match command {
            Command::Owner => {
                if value_at(&draft.sequence, "/editor_cinematic/owner").is_string() {
                    return Err(
                        "Existing controller is fixed; edit its ordinary Events explicitly".into(),
                    );
                }
                let owners: Vec<_> = doc
                    .objects()
                    .iter()
                    .filter(|o| doc.cinematic_controller(o.id).is_some())
                    .map(|o| o.id)
                    .collect();
                draft.owner = owners
                    .iter()
                    .position(|id| Some(*id) == draft.owner)
                    .and_then(|n| owners.get(n.saturating_add(1)))
                    .or_else(|| owners.first())
                    .copied();
            }
            Command::Destination => {
                let ids: Vec<_> = doc
                    .level_ids()
                    .filter(|id| *id != doc.level_id())
                    .map(str::to_owned)
                    .collect();
                draft.destination = draft.destination.as_ref().map_or_else(
                    || ids.first().cloned(),
                    |current| {
                        ids.iter()
                            .position(|id| id == current)
                            .and_then(|i| ids.get(i.saturating_add(1)))
                            .cloned()
                    },
                );
            }
            Command::Once => draft.once = !draft.once,
            _ => return Ok(false),
        }
        Ok(true)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "This focused handler consumes only its own cinematic commands."
    )]
    fn camera_options(draft: &mut Self, command: Command, doc: &Document) -> Result<bool, String> {
        match command {
            Command::Aim => {
                let row = value_at_mut(&mut draft.sequence, &format!("/steps/{}", draft.row))?;
                if value_at(row, "/step") != "camera" {
                    return Err("Choose a camera row".into());
                }
                let aim = match value_at(row, "/aim/kind").as_str() {
                    None | Some("keep") => {
                        json!({"kind":"angles","yaw_degrees":0_i32,"pitch_degrees":0_i32})
                    }
                    Some("angles") => {
                        json!({"kind":"look_at","target":{"kind":"point","position":[0_i32,0_i32,0_i32]}})
                    }
                    Some("look_at") => json!({"kind":"keep"}),
                    Some(_) => return Err("Unknown camera aim. Choose another shot.".into()),
                };
                set_aim(row, aim)?;
            }
            Command::Target | Command::AimTarget => {
                let row = value_at_mut(&mut draft.sequence, &format!("/steps/{}", draft.row))?;
                let path = if command == Command::AimTarget {
                    "/aim/target"
                } else {
                    "/motion/target"
                };
                cycle_target(value_at_mut(row, path)?, doc)?;
            }
            Command::Easing => {
                let row = value_at_mut(&mut draft.sequence, &format!("/steps/{}", draft.row))?;
                if value_at(row, "/motion/kind") != "move" {
                    return Err("Easing applies to Move".into());
                }
                let easing = if value_at(row, "/motion/easing") == "smooth" {
                    "linear"
                } else {
                    "smooth"
                };
                fields::set(value_at_mut(row, "/motion")?, json!({"easing":easing}), &[])?;
            }
            _ => return Ok(false),
        }
        draft.page = draft.page.min(draft.fields().len().saturating_sub(1) / 7);
        Ok(true)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "This focused handler consumes only its own cinematic commands."
    )]
    fn scripts(draft: &mut Self, command: Command, doc: &Document) -> Result<bool, String> {
        match command {
            Command::Script | Command::Handler => {
                let row = value_at_mut(&mut draft.sequence, &format!("/steps/{}", draft.row))?;
                if value_at(row, "/action/action") != "run_script" {
                    return Err("Choose a Script row".into());
                }
                let key = if command == Command::Script {
                    "script"
                } else {
                    "handler"
                };
                let choices = if command == Command::Script {
                    doc.script_paths()
                } else {
                    let path = value_at(row, "/action/script")
                        .as_str()
                        .ok_or("Choose a script")?;
                    doc.script_handlers(path)?
                };
                let current = value_at(row, &format!("/action/{key}"))
                    .as_str()
                    .unwrap_or_default();
                let index = choices.iter().position(|v| v == current).map_or(0, |i| {
                    i.saturating_add(1)
                        .checked_rem(choices.len().max(1))
                        .unwrap_or(0)
                });
                let next = choices.get(index).ok_or(
                    "No declared scripts or exported handlers. Author a module in Scripts first.",
                )?;
                if current != next {
                    if command == Command::Script {
                        *value_at_mut(row, "/action/handler")? = json!("");
                    }
                    *value_at_mut(row, &format!("/action/{key}"))? = json!(next);
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
