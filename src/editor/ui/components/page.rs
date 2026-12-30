//! A section and its cursor are independent. A list may scroll through objects
//! or choices without changing the identity of the form it belongs to.

use crate::editor::document::components::Capability;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) struct Page {
    pub section: Section,
    pub offset: usize,
}

impl Page {
    pub(in crate::editor) fn target(self) -> String {
        if let Section::Component(kind) = self.section {
            return format!("component.{}:{}", kind.key(), self.offset);
        }
        format!("{}:{}", self.section.key(), self.offset)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) enum Section {
    #[default]
    Hub,
    Manage,
    Component(Capability),
    Trigger,
    State,
    Events,
    Conditions,
    Actions,
    Light,
    Physics,
    Ai,
    Identity,
    Audio,
    Map,
    Finishes,
    Player,
    ChooseCondition,
    Source,
    Carry,
    Health,
    EntityHealth,
    Tools,
    Modes,
    Presets,
    Movement,
    Pistol,
    Horde,
    Windows,
    Spawns,
    Economy,
    Switches,
}

impl Section {
    pub(in crate::editor) const fn supports(self, id: Option<crate::editor::ObjectId>) -> bool {
        use crate::editor::ObjectId;
        match self {
            Self::Trigger => matches!(id, Some(ObjectId::Trigger(_))),
            Self::State | Self::Audio | Self::Manage | Self::Component(_) | Self::EntityHealth => {
                matches!(
                    id,
                    Some(ObjectId::Prop(_) | ObjectId::Door(_) | ObjectId::SpawnPoint(_))
                )
            }
            Self::Light => matches!(id, Some(ObjectId::Prop(_) | ObjectId::Light(_))),
            Self::Physics | Self::Source => {
                matches!(id, Some(ObjectId::Prop(_)))
            }
            Self::Pistol | Self::Ai | Self::Carry => {
                matches!(id, Some(ObjectId::Prop(_) | ObjectId::SpawnPoint(_)))
            }
            Self::Identity
            | Self::Events
            | Self::Conditions
            | Self::Actions
            | Self::ChooseCondition => matches!(
                id,
                Some(
                    ObjectId::Prop(_)
                        | ObjectId::Door(_)
                        | ObjectId::Trigger(_)
                        | ObjectId::Light(_)
                        | ObjectId::Audio(_)
                )
            ),
            Self::Hub
            | Self::Map
            | Self::Finishes
            | Self::Player
            | Self::Health
            | Self::Tools
            | Self::Modes
            | Self::Presets
            | Self::Movement
            | Self::Horde
            | Self::Windows
            | Self::Spawns
            | Self::Economy
            | Self::Switches => true,
        }
    }
    pub(in crate::editor) const fn first(self) -> Page {
        self.at(0)
    }

    pub(in crate::editor) const fn at(self, offset: usize) -> Page {
        Page {
            section: self,
            offset,
        }
    }

    pub(in crate::editor) const fn requires_selection(self) -> bool {
        matches!(
            self,
            Self::State
                | Self::Trigger
                | Self::Manage
                | Self::Component(_)
                | Self::Events
                | Self::Conditions
                | Self::Actions
                | Self::Light
                | Self::Physics
                | Self::Ai
                | Self::Identity
                | Self::Audio
                | Self::ChooseCondition
                | Self::Source
                | Self::Carry
                | Self::EntityHealth
                | Self::Pistol
        )
    }

    const fn key(self) -> &'static str {
        match self {
            Self::Hub => "capabilities",
            Self::Manage => "components",
            Self::Trigger => "trigger",
            Self::Component(kind) => kind.key(),
            Self::State => "state",
            Self::Events => "events",
            Self::Conditions => "conditions",
            Self::Actions => "actions",
            Self::Light => "light",
            Self::Physics => "physics",
            Self::Ai => "ai",
            Self::Identity => "identity",
            Self::Audio => "audio",
            Self::Map => "map",
            Self::Finishes => "finishes",
            Self::Player => "player-start",
            Self::ChooseCondition => "choose-condition",
            Self::Source => "source",
            Self::Carry => "carry",
            Self::Health => "health",
            Self::EntityHealth => "entity-health",
            Self::Tools => "tools",
            Self::Modes => "modes",
            Self::Presets => "presets",
            Self::Movement => "movement",
            Self::Pistol => "pistol",
            Self::Horde => "horde",
            Self::Windows => "windows",
            Self::Spawns => "spawns",
            Self::Economy => "economy",
            Self::Switches => "switches",
        }
    }
}
