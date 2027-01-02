//! Live mechanisms keep their existing movement owner. Pick clip and collider
//! names from the accepted model, and check the rig through normal admission.
use super::{Draft, profile::adjacent};
use crate::editor::document::physics_placement::{Contact, Door};
use crate::engine::level::AnimatedDoorBox;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Mechanism {
    Inspect,
    Clip(bool),
    Node(bool),
    Contact(bool),
    Duplicate,
    Remove,
    Open,
    Lock,
    Grounding,
    Power,
}

impl Mechanism {
    pub(super) const BOX_LIMIT: usize = 32;

    pub(in crate::editor) const fn unavailable(self) -> &'static str {
        match self {
            Self::Clip(_) | Self::Node(_) => {
                "Wait for the scene and reopen a model with named clips and nodes."
            }
            Self::Contact(_) => "There is only one node box.",
            Self::Remove => "An animated door needs at least one node box.",
            Self::Duplicate => "An animated door supports at most 32 node boxes.",
            Self::Power => "A wired panel takes its starting power from the circuit.",
            Self::Inspect | Self::Open | Self::Lock | Self::Grounding => {
                "Choose a visible, unlocked door or panel."
            }
        }
    }

    pub(super) const fn key(self) -> &'static str {
        match self {
            Self::Inspect => "mechanism.open",
            Self::Clip(false) => "mechanism.clip.previous",
            Self::Clip(true) => "mechanism.clip.next",
            Self::Node(false) => "mechanism.node.previous",
            Self::Node(true) => "mechanism.node.next",
            Self::Contact(false) => "mechanism.box.previous",
            Self::Contact(true) => "mechanism.box.next",
            Self::Duplicate => "mechanism.box.duplicate",
            Self::Remove => "mechanism.box.remove",
            Self::Open => "mechanism.initial-open",
            Self::Lock => "mechanism.locked",
            Self::Grounding => "mechanism.box.grounding",
            Self::Power => "mechanism.panel.power",
        }
    }
}

impl Draft {
    pub(super) fn mechanism_field(
        &self,
        action: Mechanism,
    ) -> Option<crate::editor::ui::FieldInfo> {
        use crate::editor::ui::FieldInfo;
        let door = self.properties.animated_door.as_ref();
        let selector = |next: bool, kind: &str, value: String| {
            let direction = if next { "Next" } else { "Previous" };
            FieldInfo::new(format!("{direction} {kind}"), "choice", value)
        };
        Some(match action {
            Mechanism::Clip(next) => selector(next, "clip", door?.clip.clone()),
            Mechanism::Node(next) => selector(next, "node", self.contact().ok()?.node.clone()),
            Mechanism::Contact(next) => selector(
                next,
                "box",
                self.contact_index.saturating_add(1).to_string(),
            ),
            Mechanism::Open => {
                FieldInfo::new("Starts open", "toggle", door?.initial_open.to_string())
            }
            Mechanism::Lock => FieldInfo::new("Locked", "toggle", door?.locked.to_string()),
            Mechanism::Grounding => FieldInfo::new(
                "Grounding",
                "toggle",
                self.contact().ok()?.grounding.to_string(),
            ),
            Mechanism::Power => FieldInfo::new(
                "Starts powered",
                "toggle",
                self.properties
                    .electrical_panel
                    .as_ref()?
                    .initially_on
                    .to_string(),
            ),
            Mechanism::Inspect | Mechanism::Duplicate | Mechanism::Remove => return None,
        })
    }

    pub(super) const fn mechanism_available(&self) -> bool {
        self.properties.animated_door.is_some() || self.properties.electrical_panel.is_some()
    }

    pub(super) fn contact(&self) -> Result<&AnimatedDoorBox, String> {
        self.properties
            .animated_door
            .as_ref()
            .and_then(|door| door.contacts.get(self.contact_index))
            .map(|entry| &entry.shape)
            .ok_or_else(|| "Choose a door contact first.".into())
    }

    pub(super) fn contact_mut(&mut self) -> Result<&mut AnimatedDoorBox, String> {
        self.properties
            .animated_door
            .as_mut()
            .and_then(|door| door.contacts.get_mut(self.contact_index))
            .map(|entry| &mut entry.shape)
            .ok_or_else(|| "Choose a door contact first.".into())
    }

    fn change_rig(&mut self, clip: bool, forward: bool) -> Result<(), String> {
        let asset = self
            .model
            .asset
            .as_ref()
            .ok_or("Wait for the scene, then reopen this mechanism.")?;
        let door = self
            .properties
            .animated_door
            .as_mut()
            .ok_or("Select an animated door.")?;
        if clip {
            let names = asset
                .model
                .animations
                .iter()
                .map(|animation| animation.name.as_str());
            choose_name(&mut door.clip, names, forward)
        } else {
            let name = &mut door
                .contacts
                .get_mut(self.contact_index)
                .ok_or("Select a contact box.")?
                .shape
                .node;
            choose_name(
                name,
                asset.model.nodes.iter().map(|node| node.name.as_str()),
                forward,
            )
        }
    }

    fn door_mut(&mut self) -> Result<&mut Door, String> {
        self.properties
            .animated_door
            .as_mut()
            .ok_or_else(|| "Select an animated door.".into())
    }

    pub(super) fn mechanism(&mut self, command: Mechanism) -> Result<(), String> {
        let index = self.contact_index;
        match command {
            Mechanism::Inspect => self.page = super::Page::Mechanism,
            Mechanism::Clip(next) => self.change_rig(true, next)?,
            Mechanism::Node(next) => self.change_rig(false, next)?,
            Mechanism::Contact(next) => {
                self.contact_index = adjacent(index, self.door_mut()?.contacts.len(), next);
            }
            Mechanism::Open => {
                let door = self.door_mut()?;
                door.initial_open = !door.initial_open;
            }
            Mechanism::Lock => {
                let door = self.door_mut()?;
                door.locked = !door.locked;
            }
            Mechanism::Grounding => {
                let shape = self.contact_mut()?;
                shape.grounding = !shape.grounding;
            }
            Mechanism::Duplicate => {
                let door = self.door_mut()?;
                if door.contacts.len() >= Mechanism::BOX_LIMIT {
                    return Err("An animated door supports at most 32 node boxes.".into());
                }
                let entry = door.contacts.get(index).ok_or("Select a contact box.")?;
                door.contacts.push(Contact {
                    original: entry.original,
                    shape: entry.shape.clone(),
                });
                self.contact_index = door.contacts.len().saturating_sub(1);
            }
            Mechanism::Remove => {
                let door = self.door_mut()?;
                if door.contacts.len() <= 1 || index >= door.contacts.len() {
                    return Err("An animated door needs at least one node box.".into());
                }
                drop(door.contacts.remove(index));
                self.contact_index = index.min(door.contacts.len().saturating_sub(1));
            }
            Mechanism::Power => {
                if self.panel_circuit.is_some() {
                    return Err("A wired panel takes its starting power from the circuit.".into());
                }
                let panel = self
                    .properties
                    .electrical_panel
                    .as_mut()
                    .ok_or("Select a panel.")?;
                panel.initially_on = !panel.initially_on;
            }
        }
        Ok(())
    }
}

fn choose_name<'a>(
    current: &mut String,
    names: impl Iterator<Item = &'a str>,
    forward: bool,
) -> Result<(), String> {
    let options: Vec<_> = names.filter(|name| !name.trim().is_empty()).collect();
    let index = options
        .iter()
        .position(|name| *name == current.as_str())
        .map_or(0, |index| adjacent(index, options.len(), forward));
    let next = options
        .get(index)
        .ok_or("The loaded model has no named choices.")?;
    current.clear();
    current.push_str(next);
    Ok(())
}
