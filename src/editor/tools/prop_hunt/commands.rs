//! Closed set of native commands and the semantic target of each row.
use super::{App, Popup, Slot};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Section {
    Rules,
    Starts,
    Models,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Phase {
    Setup,
    Hunt,
}

impl Phase {
    pub(in crate::editor) const fn key(self) -> &'static str {
        match self {
            Self::Setup => "setup_seconds",
            Self::Hunt => "hunt_seconds",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Filter {
    Eligible,
    All,
    Allowed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Field {
    Duration(Phase),
    Search,
    X,
    Z,
    Facing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Command {
    Open,
    Enable(bool),
    Section(Section),
    Edit(Field),
    Confirm,
    CancelInput,
    ClearSearch,
    Filter(Filter),
    Page(bool),
    ToggleModel(usize),
    Inspect(usize),
    Refresh,
    Start(Slot),
    Remove(Slot),
    Turn(bool),
    Frame,
    PickFloor,
    ApplyStart,
    CancelStart,
}

impl Command {
    pub(in crate::editor) const fn unavailable(self) -> &'static str {
        match self {
            Self::Page(false) => "Already on the first page.",
            Self::Page(true) => "Already on the last page.",
            Self::ToggleModel(_) => "No eligible placement. Choose Details for the exact reason.",
            Self::ApplyStart => "Choose a safe position and finish the floor pick first.",
            Self::Frame => "Choose a floor under this start to frame it.",
            Self::Enable(true) => "Disable Zombie Horde before enabling Prop Hunt.",
            Self::ClearSearch => "The filter is already clear.",
            Self::Section(_) | Self::Edit(_) => "Enable Prop Hunt to edit its settings.",
            Self::Open
            | Self::Enable(false)
            | Self::Confirm
            | Self::CancelInput
            | Self::Filter(_)
            | Self::Inspect(_)
            | Self::Refresh
            | Self::Start(_)
            | Self::Remove(_)
            | Self::Turn(_)
            | Self::PickFloor
            | Self::CancelStart => "Return to Prop Hunt and choose a current item.",
        }
    }

    pub(in crate::editor) const fn key(self) -> &'static str {
        match self {
            Self::Open => "prop-hunt.open",
            Self::Enable(true) => "prop-hunt.enable",
            Self::Enable(false) => "prop-hunt.disable",
            Self::Section(Section::Rules) => "prop-hunt.rules",
            Self::Section(Section::Starts) => "prop-hunt.starts",
            Self::Section(Section::Models) => "prop-hunt.models",
            Self::Edit(Field::Duration(Phase::Setup)) => "prop-hunt.setup-seconds",
            Self::Edit(Field::Duration(Phase::Hunt)) => "prop-hunt.hunt-seconds",
            Self::Edit(Field::Search) => "prop-hunt.search",
            Self::Edit(Field::X) => "prop-hunt.start.x",
            Self::Edit(Field::Z) => "prop-hunt.start.z",
            Self::Edit(Field::Facing) => "prop-hunt.start.facing",
            Self::Confirm => "prop-hunt.field.apply",
            Self::CancelInput => "prop-hunt.field.cancel",
            Self::ClearSearch => "prop-hunt.search.clear",
            Self::Filter(Filter::All) => "prop-hunt.models.all",
            Self::Filter(Filter::Eligible) => "prop-hunt.models.eligible",
            Self::Filter(Filter::Allowed) => "prop-hunt.models.allowed",
            Self::Page(true) => "prop-hunt.models.next",
            Self::Page(false) => "prop-hunt.models.previous",
            Self::ToggleModel(_) => "prop-hunt.model.toggle",
            Self::Inspect(_) => "prop-hunt.model.details",
            Self::Refresh => "prop-hunt.refresh",
            Self::Start(_) => "prop-hunt.start.edit",
            Self::Remove(_) => "prop-hunt.start.remove",
            Self::Turn(false) => "prop-hunt.start.left",
            Self::Turn(true) => "prop-hunt.start.right",
            Self::Frame => "prop-hunt.start.frame",
            Self::PickFloor => "prop-hunt.start.pick",
            Self::ApplyStart => "prop-hunt.start.apply",
            Self::CancelStart => "prop-hunt.start.cancel",
        }
    }

    pub(in crate::editor) fn target(self, app: &App) -> Option<String> {
        let Some(Popup::PropHunt(panel)) = &app.popup else {
            return None;
        };
        match self {
            Self::Inspect(index) | Self::ToggleModel(index) => {
                Some(panel.models.rows.get(index)?.id.clone())
            }
            Self::Start(slot) | Self::Remove(slot) => Some(slot.target()),
            Self::Turn(_)
            | Self::Frame
            | Self::PickFloor
            | Self::ApplyStart
            | Self::CancelStart
            | Self::Edit(Field::X | Field::Z | Field::Facing) => {
                Some(panel.start.as_ref()?.slot.target())
            }
            Self::Confirm | Self::CancelInput => match panel.input.as_ref()?.field {
                Field::Duration(phase) => Some(phase.key().into()),
                Field::Search => Some("search".into()),
                Field::X | Field::Z | Field::Facing => Some(panel.start.as_ref()?.slot.target()),
            },
            Self::Open
            | Self::Enable(_)
            | Self::Section(_)
            | Self::Edit(Field::Duration(_) | Field::Search)
            | Self::ClearSearch
            | Self::Filter(_)
            | Self::Page(_)
            | Self::Refresh => None,
        }
    }
}
