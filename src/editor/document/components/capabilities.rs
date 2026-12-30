//! Component owners and their typed, atomic mutations. Spawn points edit the
//! component list of their assigned template, never a shadow list on the point.

use super::{Document, ObjectId, Target, capability_object_mut, component_array, objects, values};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Capability {
    Health,
    Interactable,
    Animation,
    Audio,
    Light,
    Material,
    Lifetime,
    Steam,
    Water,
    NavAgent,
    NavObstacle,
    Ai,
    LightResponse,
    Fade,
    Glow,
    Carry,
    NpcPistol,
    Balloon,
}

impl Capability {
    pub(in crate::editor) const ALL: [Self; 18] = [
        Self::Interactable,
        Self::Health,
        Self::Animation,
        Self::Audio,
        Self::Light,
        Self::Material,
        Self::NavAgent,
        Self::Ai,
        Self::LightResponse,
        Self::Carry,
        Self::NpcPistol,
        Self::NavObstacle,
        Self::Lifetime,
        Self::Steam,
        Self::Water,
        Self::Fade,
        Self::Glow,
        Self::Balloon,
    ];

    pub(in crate::editor) const fn key(self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Interactable => "interactable",
            Self::Animation => "animation",
            Self::Audio => "audio",
            Self::Light => "light",
            Self::Material => "material",
            Self::Lifetime => "lifetime",
            Self::Steam => "steam",
            Self::Water => "water",
            Self::NavAgent => "nav_agent",
            Self::NavObstacle => "nav_obstacle",
            Self::Ai => "ai",
            Self::LightResponse => "light_response",
            Self::Fade => "fade",
            Self::Glow => "glow",
            Self::Carry => "carry",
            Self::NpcPistol => "npc_pistol",
            Self::Balloon => "balloon",
        }
    }

    pub(in crate::editor) fn record(self, owner: &Value) -> Option<&Value> {
        owner
            .get("components")?
            .as_array()?
            .iter()
            .find(|item| item.get("component").and_then(Value::as_str) == Some(self.key()))
    }

    fn removal_blocked(self, owner: &Value) -> Option<&'static str> {
        let has = |kind: Self| kind.record(owner).is_some();
        if self == Self::NavAgent && has(Self::Ai) {
            Some("Remove AI before its navigation body.")
        } else if self == Self::Ai
            && (has(Self::Carry) || has(Self::LightResponse) || has(Self::NpcPistol))
        {
            Some("Remove Carry, Light response and NPC pistol before AI.")
        } else if self == Self::Light
            && owner
                .get("emission_overrides")
                .and_then(Value::as_object)
                .is_some_and(|slots| !slots.is_empty())
        {
            Some("Remove material emission overrides before the light controller.")
        } else {
            None
        }
    }

    pub(in crate::editor) fn blocked(
        self,
        doc: &Document,
        id: ObjectId,
        removing: bool,
    ) -> Option<&'static str> {
        let Some(owner) = doc.capability_object(id) else {
            return Some("Assign a spawn template first.");
        };
        let has = |kind: Self| kind.record(owner).is_some();
        if has(self) != removing {
            return Some("The component list changed. Open it again.");
        }
        if removing {
            return self.removal_blocked(owner);
        }
        if matches!(id, ObjectId::Door(_))
            && matches!(
                self,
                Self::Animation
                    | Self::NavAgent
                    | Self::Ai
                    | Self::LightResponse
                    | Self::Carry
                    | Self::NpcPistol
                    | Self::Balloon
            )
        {
            return Some("Choose a prop or spawn template for this component.");
        }
        if let ObjectId::Prop(index) = id
            && let Some(prop) = doc.level().props.get(index)
        {
            if prop.is_physics_movable() && self != Self::Audio {
                return Some("Movable physics items support attached audio only.");
            }
            if prop.has_fixed_physics_shape()
                && matches!(
                    self,
                    Self::Animation | Self::Ai | Self::Balloon | Self::Lifetime
                )
            {
                return Some("Remove fixed physics before adding motion or lifetime.");
            }
            if (has(Self::Light) || !prop.lights.is_empty())
                && matches!(self, Self::Animation | Self::Ai | Self::Balloon)
            {
                return Some("Remove fixed lighting before adding motion.");
            }
            if self == Self::Light
                && (prop.float.is_some()
                    || has(Self::Animation)
                    || has(Self::Ai)
                    || has(Self::Balloon))
            {
                return Some("Light controllers need a fixed prop.");
            }
            if self == Self::Balloon && prop.float.is_some() {
                return Some("An anchored balloon cannot float.");
            }
        }
        if self == Self::Ai && !has(Self::NavAgent) {
            return Some("Add a navigation body first.");
        }
        if matches!(self, Self::LightResponse | Self::Carry | Self::NpcPistol) && !has(Self::Ai) {
            return Some("Add AI and a navigation body first.");
        }
        if self == Self::Carry && has(Self::NpcPistol) {
            return Some("Remove the NPC pistol before adding an item handoff.");
        }
        if self == Self::NpcPistol
            && (has(Self::Carry)
                || owner
                    .get("shadow_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                || ["physics", "feltling"]
                    .iter()
                    .any(|key| owner.get(key).is_some_and(|v| !v.is_null()))
                || !matches!(
                    owner.get("model").and_then(Value::as_str),
                    Some("mannequin" | "core:mannequin_black")
                ))
        {
            return Some("Use a visible navigating mannequin without Carry or physics.");
        }
        None
    }

    fn initial(self, choices: &[String]) -> Result<Value, String> {
        let required = |index: usize| {
            choices
                .get(index)
                .filter(|value| !value.trim().is_empty())
                .ok_or("Choose the required component assets first.")
        };
        let mut record = match self {
            Self::Health => json!({"max_hp":6_u16,"starting_hp":6_u16}),
            Self::Interactable => json!({"prompt":"Interact","enabled":true}),
            Self::Animation => json!({"clip": required(0)?}),
            Self::Audio => json!({"sound":required(0)?}),
            Self::Material => json!({"variants":[{"name":"default","emission_scale":1.0_f32}]}),
            Self::Lifetime => json!({"seconds":30.0_f32}),
            Self::NavAgent => json!({"radius":0.3_f32,"speed_mps":1.2_f32}),
            Self::Carry => {
                json!({"item":required(0)?, "socket":required(1)?, "idle_clip":required(2)?, "walk_clip":required(3)?})
            }
            Self::NpcPistol => json!({"enabled":false,"targets":[]}),
            Self::Light
            | Self::LightResponse
            | Self::Steam
            | Self::Water
            | Self::NavObstacle
            | Self::Ai
            | Self::Fade
            | Self::Glow
            | Self::Balloon => json!({}),
        };
        drop(
            record
                .as_object_mut()
                .ok_or("Invalid component")?
                .insert("component".into(), self.key().into()),
        );
        Ok(record)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum VariantCommand {
    Add,
    Move(usize, bool),
    Remove(usize),
}

impl Document {
    pub(in crate::editor) fn add_component(
        &mut self,
        id: ObjectId,
        kind: Capability,
        choices: &[String],
    ) -> Result<(), String> {
        if let Some(reason) = kind.blocked(self, id, false) {
            return Err(reason.into());
        }
        let value = kind.initial(choices)?;
        let mut raw = self.raw().clone();
        if kind == Capability::Carry
            && let Some(item) = value.get("item").and_then(Value::as_str)
        {
            objects::pin_referenced_id(&mut raw, self.level(), item)?;
        }
        component_array(capability_object_mut(&mut raw, id)?)?.push(value);
        self.accept_edit(raw)
    }

    pub(in crate::editor) fn remove_component(
        &mut self,
        id: ObjectId,
        kind: Capability,
    ) -> Result<(), String> {
        if let Some(reason) = kind.blocked(self, id, true) {
            return Err(reason.into());
        }
        let mut raw = self.raw().clone();
        let entries = component_array(capability_object_mut(&mut raw, id)?)?;
        let index = entries
            .iter()
            .position(|entry| entry.get("component").and_then(Value::as_str) == Some(kind.key()))
            .ok_or("Component changed. Open it again.")?;
        drop(entries.remove(index));
        self.accept_edit(raw)
    }

    pub(in crate::editor) fn edit_variant(
        &mut self,
        id: ObjectId,
        command: VariantCommand,
    ) -> Result<usize, String> {
        let mut raw = self.raw().clone();
        let material = values::record_mut(
            capability_object_mut(&mut raw, id)?,
            Target::Component("material"),
        )?;
        let variants = material
            .get_mut("variants")
            .and_then(Value::as_array_mut)
            .ok_or("No material variants")?;
        let index = match command {
            VariantCommand::Add => {
                let name = (1..=variants.len().saturating_add(1))
                    .map(|n| format!("variant_{n}"))
                    .find(|name| {
                        !variants
                            .iter()
                            .any(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
                    })
                    .ok_or("Choose a unique variant name.")?;
                variants.push(json!({"name":name, "emission_scale":1.0_f32}));
                variants.len().saturating_sub(1)
            }
            VariantCommand::Remove(index) => {
                if variants.len() <= 1 || index >= variants.len() {
                    return Err("Keep at least one material variant.".into());
                }
                drop(variants.remove(index));
                index.min(variants.len().saturating_sub(1))
            }
            VariantCommand::Move(index, forward) => {
                let destination = if forward {
                    index.checked_add(1)
                } else {
                    index.checked_sub(1)
                }
                .ok_or("Cannot move past the first variant.")?;
                if destination >= variants.len() || index >= variants.len() {
                    return Err("Choose another position in the variant list.".into());
                }
                variants.swap(index, destination);
                destination
            }
        };
        self.accept_edit(raw)?;
        Ok(index)
    }

    pub(super) fn rename_variant(
        &mut self,
        mut raw: Value,
        id: ObjectId,
        index: usize,
        name: &str,
    ) -> Result<(), String> {
        if name.trim().is_empty() || name.trim() != name {
            return Err("Provide a variant name without leading or trailing spaces.".into());
        }
        let material = values::record_mut(
            capability_object_mut(&mut raw, id)?,
            Target::Component("material"),
        )?;
        let variant = material
            .get_mut("variants")
            .and_then(|v| v.get_mut(index))
            .and_then(Value::as_object_mut)
            .ok_or("Material variant changed.")?;
        let previous = variant.insert("name".into(), name.into());
        if let Some(Value::String(old)) = previous {
            if old == name {
                return Ok(());
            }
            if !self.script_paths().is_empty() {
                return Err(
                    "Unlink scripts that may refer to this material variant before renaming."
                        .into(),
                );
            }
            if material.get("current").and_then(Value::as_str) == Some(old.as_str()) {
                drop(material.insert("current".into(), name.into()));
            }
            self.retarget_component_slot(
                &mut raw,
                id,
                super::identity::slots::Slot::Variant,
                &old,
                name,
            )?;
        }
        self.accept_edit(raw)
    }
}
