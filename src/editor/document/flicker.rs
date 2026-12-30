//! Native forms compile to existing emission records and bounded editable Luau.
//! No renderer state or independent lighting scheduler belongs to the editor.
use super::{Document, ObjectId, objects};
use crate::engine::project::ProjectPath;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub use crate::engine::project::flicker::Flicker;
use crate::engine::project::flicker::members;

pub(super) struct Controller<'a> {
    pub owner: usize,
    pub identity: &'a str,
    pub settings: &'a Flicker,
    pub members: Vec<&'a String>,
    pub authored_on: bool,
    pub previous: Option<Value>,
}

impl Document {
    pub(crate) fn flicker_owner(&self, id: ObjectId) -> Result<Option<(usize, Value)>, String> {
        let ObjectId::Light(index) = id else {
            return Err("Select a placed light fixture".into());
        };
        let ids = self.level().light_instance_ids();
        let identity = ids.get(index).ok_or("Selected fixture no longer exists")?;
        let mut active = None;
        let mut disabled = None;
        for (i, light) in self
            .raw()
            .get("ceiling_lights")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let Some(meta) = light.get("editor_flicker") else {
                continue;
            };
            if meta.pointer("/settings/enabled").and_then(Value::as_bool) == Some(true) {
                if meta
                    .get("members")
                    .and_then(Value::as_array)
                    .is_some_and(|members| members.iter().any(|v| v.as_str() == Some(identity)))
                {
                    if active.is_some() {
                        return Err(
                            "Overlapping flicker controllers: disable the old controllers first"
                                .into(),
                        );
                    }
                    active = Some((i, meta.clone()));
                }
            } else if i == index {
                disabled = Some((i, meta.clone()));
            }
        }
        Ok(active.or(disabled))
    }
    pub(crate) fn flicker_config(&self, id: ObjectId) -> Result<Flicker, String> {
        if let Some((_, meta)) = self.flicker_owner(id)? {
            return serde_json::from_value(
                meta.get("settings")
                    .cloned()
                    .ok_or("Missing flicker settings")?,
            )
            .map_err(|e| format!("Flicker settings: {e}"));
        }
        let ObjectId::Light(index) = id else {
            return Err("Select a light fixture".into());
        };
        let light = self
            .level()
            .ceiling_lights
            .get(index)
            .ok_or("Missing fixture")?;
        Ok(Flicker {
            circuit: light.switch_group.is_some(),
            ..Flicker::default()
        })
    }
    pub(crate) fn flicker_script(&self, id: ObjectId) -> Result<Option<String>, String> {
        Ok(self.flicker_owner(id)?.and_then(|(_, meta)| {
            meta.get("script")
                .and_then(Value::as_str)
                .map(str::to_owned)
        }))
    }
    pub(crate) fn flicker_members(
        &self,
        id: ObjectId,
        circuit: bool,
    ) -> Result<Vec<usize>, String> {
        let ObjectId::Light(index) = id else {
            return Err("Select a placed light fixture".into());
        };
        members(self.level(), index, circuit)
    }
    pub(crate) fn apply_flicker(
        &mut self,
        id: ObjectId,
        settings: &Flicker,
        take_control: bool,
    ) -> Result<(), String> {
        settings.validate()?;
        let old = self.flicker_owner(id)?;
        if !take_control && self.flicker_config(id)? == *settings {
            return Ok(());
        }
        let members = if settings.enabled {
            self.flicker_members(id, settings.circuit)?
        } else {
            Vec::new()
        };
        // All members have the selected fixture's switch group. The panel
        // owns a circuit as a whole, so one lookup covers the group.
        if members
            .first()
            .is_some_and(|index| self.panel_owns_fixture(*index))
        {
            return Err(
                "This fixture belongs to an electrical panel. Unlink it before adding flicker."
                    .into(),
            );
        }
        let ids = self.level().light_instance_ids();
        let requested = members
            .iter()
            .filter_map(|i| ids.get(*i).map(String::as_str))
            .collect();
        if crate::engine::project::flicker::overlaps(
            self.raw(),
            old.as_ref().map(|v| v.0),
            &requested,
        ) {
            return Err(
                "This circuit overlaps another flicker controller. Disable that controller first."
                    .into(),
            );
        }
        let mut raw = self.raw().clone();
        self.release_flicker(&mut raw, old.clone(), take_control)?;
        // Pin derived fixture IDs before edits, so later insert/delete operations cannot retarget scripts.
        for (i, identity) in ids.iter().enumerate() {
            drop(
                objects::object_mut(&mut raw, ObjectId::Light(i))?
                    .insert("id".into(), json!(identity)),
            );
        }
        let ObjectId::Light(index) = id else {
            return Err("Select a light fixture".into());
        };
        let owner = old.as_ref().map_or(index, |(controller, _)| *controller);
        let identity = ids.get(owner).ok_or("Missing stable fixture identity")?;
        let authored_on = self
            .level()
            .ceiling_lights
            .get(owner)
            .ok_or("Missing fixture")?
            .enabled;
        let member_ids: Vec<_> = members.iter().filter_map(|i| ids.get(*i)).collect();
        if settings.enabled {
            for i in &members {
                let light = objects::object_mut(&mut raw, ObjectId::Light(*i))?;
                drop(light.insert("switchable".into(), json!(true)));
            }
        }
        self.stage_flicker(
            raw,
            Controller {
                owner,
                identity,
                settings,
                members: member_ids,
                authored_on,
                previous: old.map(|(_, metadata)| metadata),
            },
        )
    }

    pub(super) fn stage_flicker(
        &mut self,
        mut raw: Value,
        controller: Controller<'_>,
    ) -> Result<(), String> {
        let Controller {
            owner,
            identity,
            settings,
            members,
            authored_on,
            previous,
        } = controller;
        let id = ObjectId::Light(owner);
        let mut record = previous.unwrap_or_else(|| json!({}));
        let metadata = record.as_object_mut().ok_or("Invalid flicker metadata")?;
        let prior = metadata
            .entry("settings")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or("Invalid flicker settings")?;
        let Value::Object(fields) = json!(settings) else {
            return Err("Expected illumination settings".into());
        };
        prior.extend(fields);
        drop(metadata.insert("members".into(), json!(members)));
        drop(metadata.insert("authored_on".into(), json!(authored_on)));
        drop(metadata.remove("script"));
        drop(metadata.remove("generated_hash"));
        let target = objects::object_mut(&mut raw, id)?;
        if target.contains_key("editor_flicker") {
            return Err("The new controller already has flicker settings. Keep it separate or clear those settings first.".into());
        }
        drop(target.insert("editor_flicker".into(), record));
        if !settings.enabled {
            return self.accept_edit(raw);
        }
        let source = flicker_source(identity, settings, authored_on);
        let hash = crate::engine::package::hash::digest_hex(&Sha256::digest(source.as_bytes()));
        let _created = self.create_script_edit(raw, &source, |candidate, path| {
            let meta = objects::object_mut(candidate, id)?
                .get_mut("editor_flicker")
                .and_then(Value::as_object_mut)
                .ok_or("Missing flicker metadata")?;
            drop(meta.insert("script".into(), json!(path)));
            drop(meta.insert("generated_hash".into(), json!(hash)));
            Ok(())
        })?;
        Ok(())
    }

    pub(super) fn release_flicker(
        &self,
        raw: &mut Value,
        old: Option<(usize, Value)>,
        take_control: bool,
    ) -> Result<(), String> {
        if let Some((owner, meta)) = old {
            if let Some(path) = meta.get("script").and_then(Value::as_str) {
                let text = self.module_source(&ProjectPath::new(path.to_owned())?)?;
                if meta.get("generated_hash").and_then(Value::as_str)
                    != Some(
                        crate::engine::package::hash::digest_hex(&Sha256::digest(text.as_bytes()))
                            .as_str(),
                    )
                    && !take_control
                {
                    return Err("Custom Luau owns this controller. Use 'Replace link / keep source' explicitly; edits and files are never overwritten.".into());
                }
                if self
                    .manifest()
                    .scripts
                    .iter()
                    .chain(self.manifest().levels.iter().flat_map(|l| &l.scripts))
                    .any(|p| p.as_str() == path)
                {
                    return Err("This module is shared by the project manifest; remove that shared link before replacing its controller".into());
                }
                super::behavior::unlink_owned_script(raw, path)?;
            }
            drop(objects::object_mut(raw, ObjectId::Light(owner))?.remove("editor_flicker"));
        }
        Ok(())
    }
}

fn flicker_source(id: &str, settings: &Flicker, authored_on: bool) -> String {
    let target = super::behavior::luau(&json!(id), 0);
    format!(
        r#"--!strict
-- Editable light flicker. Native api.light switches the fixture or its shared circuit.
-- Flicker follows the live light control.
-- The selected fixture OR its shared circuit is controlled by this module.
-- Link pause/resume/mute/steady/reset handlers in Events / scripts; no wait loops.
-- Direct set_light actions may be superseded by the next flicker edge. Use mute to keep it off.
local target = {target}
local steadySeconds, darkSeconds, gapSeconds = {steady}, {dark}, {gap}
local pulseCount, startDelay = {pulses}, {delay}
local clock = -startDelay
local paused, muted = {paused}, {muted}
local last = nil
local missing = false
local function write(api, on)
    if missing then return end
    if not api.exists(target) then
        missing = true
        api.notice("Flicker target missing: " .. target)
        return
    end
    if last ~= on then api.light(target, on); last = on end
end
local function state()
    if clock < 0 then return true end
    local phase = clock % (steadySeconds + pulseCount * (darkSeconds + gapSeconds))
    return phase < steadySeconds or (phase - steadySeconds) % (darkSeconds + gapSeconds) >= darkSeconds
end
return {{
    checkpoint_state = function()
        return {{ clock = clock, paused = paused, muted = muted, last = last, missing = missing }}
    end,
    restore_state = function(saved)
        clock, paused, muted = saved.clock, saved.paused, saved.muted
        last, missing = saved.last, saved.missing
    end,
    start = function(api, event)
        if muted then write(api, false) elseif paused then write(api, true) else write(api, state()) end
    end,
    update = function(api, event)
        if paused or muted or missing then return end
        clock += event.dt
        write(api, state())
    end,
    pause = function(api, event) paused = true end,
    resume = function(api, event) paused = false; muted = false; last = nil; write(api, state()) end,
    mute = function(api, event) muted = true; last = nil; write(api, false) end,
    steady = function(api, event) paused = true; muted = false; last = nil; write(api, true) end,
    reset = function(api, event)
        clock = -startDelay; paused = {paused}; muted = {muted}; missing = false; last = nil
        if muted then write(api, false) elseif paused then write(api, true) else write(api, state()) end
    end,
}}
"#,
        steady = settings.steady,
        dark = settings.dark,
        gap = settings.gap,
        pulses = settings.pulses,
        delay = settings.delay,
        paused = !settings.autostart,
        muted = !authored_on
    )
}

pub(super) fn check_delete(
    raw: &Value,
    level: &crate::engine::level::LevelDef,
    id: ObjectId,
) -> Result<(), String> {
    let ObjectId::Light(index) = id else {
        return Ok(());
    };
    let ids = level.light_instance_ids();
    let identity = ids.get(index).ok_or("Missing fixture")?;
    for light in raw
        .get("ceiling_lights")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if light
            .pointer("/editor_flicker/settings/enabled")
            .and_then(Value::as_bool)
            == Some(true)
            && light
                .pointer("/editor_flicker/members")
                .and_then(Value::as_array)
                .is_some_and(|members| members.iter().any(|m| m.as_str() == Some(identity)))
        {
            return Err("Disable illumination flicker before deleting one of its fixtures. Source files will be kept.".into());
        }
    }
    Ok(())
}
