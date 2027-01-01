//! One immutable ballot per lobby. Only the host owns a clock and resolves it.

use super::package::SourceMap;
use super::protocol::map_display_name;
use super::{PlayerName, transport};
use crate::engine::loader::LevelManager;
use crate::engine::materials::RawImage;
use crate::engine::package::{
    archive,
    world::{PackageFileIdentity, PackageRevision},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(in crate::game) const MAX_CHOICES: usize = 4;
pub(in crate::game) const HOST: u64 = 0;
const VOTING: Duration = Duration::from_secs(20);
const ANNOUNCEMENT: Duration = Duration::from_secs(3);
// One 16:9 RGBA preview fits one existing 64 KiB data frame.
const PREVIEW_WIDTH: u32 = 160;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct Choice {
    pub(in crate::game) title: String,
    pub(super) member: String,
    pub(super) width: u32,
    #[serde(skip)]
    pub(in crate::game) image: Option<Arc<RawImage>>,
}

// Preview pixels are immutable and rendered separately from cached text.
impl std::hash::Hash for Choice {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.title.hash(state);
        self.member.hash(state);
    }
}

impl Choice {
    pub(super) fn preview_size(&self) -> Result<usize, String> {
        if !transport::valid_member(&self.member)
            || map_display_name(&self.title) != self.title
            || self.width > PREVIEW_WIDTH
            || !self.width.is_multiple_of(16)
        {
            return Err("Invalid lobby map description".into());
        }
        usize::try_from(self.width.saturating_mul(self.height()).saturating_mul(4))
            .map_err(|error| error.to_string())
    }

    pub(super) const fn height(&self) -> u32 {
        (self.width / 16).saturating_mul(9)
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::game) enum Phase {
    Waiting,
    Voting(u64),
    Winner(usize),
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct Snapshot {
    pub(in crate::game) phase: Phase,
    pub(in crate::game) players: Vec<String>,
    pub(in crate::game) totals: Vec<u8>,
    pub(in crate::game) mine: Option<usize>,
    pub(in crate::game) me: usize,
}

impl Snapshot {
    pub(super) fn valid(&self, options: usize) -> bool {
        let votes = self.totals.iter().copied().map(usize::from).sum::<usize>();
        (2..=4).contains(&self.players.len())
            && (1..self.players.len()).contains(&self.me)
            && self
                .players
                .iter()
                .all(|name| PlayerName::parse(name).is_some())
            && self.totals.len() == options
            && votes <= self.players.len()
            && self
                .mine
                .is_none_or(|i| self.totals.get(i).is_some_and(|n| *n > 0))
            && match self.phase {
                Phase::Waiting => votes == 0,
                Phase::Voting(seconds) => (1..=VOTING.as_secs()).contains(&seconds),
                Phase::Winner(i) => i < options && self.totals.get(i) == self.totals.iter().max(),
            }
    }
}

struct Player {
    connection: u64,
    name: PlayerName,
    vote: Option<usize>,
}

enum Round {
    Waiting,
    Voting(Instant),
    Won { index: usize, announced: Instant },
}

pub(in crate::game) struct Lobby {
    pub(in crate::game) choices: Arc<[Choice]>,
    pub(in crate::game) seats: usize,
    maps: Vec<SourceMap>,
    players: Vec<Player>,
    round: Round,
    last_phase: Option<Phase>,
    pub(in crate::game) loading: Option<u64>,
}

impl Lobby {
    /// Runs on Explore's catalogue worker, without loading a playable world.
    pub(in crate::game) fn prepare(
        manager: &LevelManager,
        selected: &[usize],
        host: PlayerName,
    ) -> Result<Self, String> {
        if !(1..=MAX_CHOICES).contains(&selected.len()) {
            return Err("Choose between one and four maps.".into());
        }
        let mut seats = 4;
        let mut maps = Vec::new();
        let mut choices = Vec::new();
        let cards = manager.menu_cards(usize::MAX, selected);
        let names = manager.menu_names();
        for &row in selected {
            let entry = manager
                .get_menu_entry(row)
                .ok_or("Map list changed. Select the maps again.")?;
            let (revision, opened, _guard) =
                PackageRevision::open_matching(&entry.path, &entry.id, |file| {
                    let bytes = file.metadata().map_err(|error| error.to_string())?.len();
                    if bytes == 0 || bytes > archive::MAX_PROJECT_TRANSPORT_BYTES {
                        return Err(format!(
                            "{} exceeds the multiplayer transfer limit.",
                            entry.name
                        ));
                    }
                    let identity = PackageFileIdentity::from_file(file)?;
                    Ok(entry
                        .retained_file
                        .as_deref()
                        .is_none_or(|expected| expected == &identity))
                })?
                .ok_or("The installed map changed. Select the maps again.")?;
            if let Some((_, starts)) = crate::engine::game_mode::prop_hunt(&opened.level) {
                seats = seats.min(starts.capacity());
            }
            let image = cards.images.get(&row).map(|image| {
                image
                    .downscaled_to(PREVIEW_WIDTH)
                    .map_or_else(|| Arc::clone(image), Arc::new)
            });
            let choice = Choice {
                title: map_display_name(names.get(row).unwrap_or(&entry.name)),
                member: entry.id.clone(),
                width: image.as_ref().map_or(0, |preview| preview.width),
                image,
            };
            let _bytes = choice.preview_size()?;
            let mut offered = entry.clone();
            offered.name.clone_from(&choice.title);
            maps.push(SourceMap {
                entry: offered,
                revision,
            });
            choices.push(choice);
        }
        if !cards.current() {
            return Err("The map list changed. Select the maps again.".into());
        }
        Ok(Self {
            choices: choices.into(),
            seats,
            maps,
            players: vec![Player {
                connection: HOST,
                name: host,
                vote: None,
            }],
            round: Round::Waiting,
            last_phase: None,
            loading: None,
        })
    }

    pub(in crate::game) const fn open(&self) -> bool {
        !matches!(
            self.round,
            Round::Won {
                index: _,
                announced: _
            }
        )
    }

    pub(in crate::game) fn join(&mut self, connection: u64, name: PlayerName) {
        if self.open() && self.players.len() < self.seats && !self.contains(connection) {
            self.players.push(Player {
                connection,
                name,
                vote: None,
            });
            self.last_phase = None;
        }
    }

    pub(in crate::game) fn contains(&self, connection: u64) -> bool {
        self.players.iter().any(|p| p.connection == connection)
    }

    pub(in crate::game) fn leave(&mut self, connection: u64) {
        if self.open() && self.contains(connection) {
            self.players.retain(|p| p.connection != connection);
            self.last_phase = None;
        }
    }

    pub(in crate::game) fn start(&mut self, now: Instant) {
        if matches!(self.round, Round::Waiting)
            && let Some(end) = now.checked_add(VOTING)
        {
            self.round = Round::Voting(end);
        }
    }

    pub(in crate::game) fn vote(&mut self, connection: u64, index: usize, received: Instant) {
        if let Round::Voting(end) = self.round
            && received < end
            && end.duration_since(received) <= VOTING
            && index < self.choices.len()
            && let Some(player) = self.players.iter_mut().find(|p| p.connection == connection)
            && player.vote != Some(index)
        {
            player.vote = Some(index);
            self.last_phase = None;
        }
    }

    fn totals(&self) -> Vec<u8> {
        let mut counts = vec![0_u8; self.choices.len()];
        for vote in self.players.iter().filter_map(|player| player.vote) {
            if let Some(count) = counts.get_mut(vote) {
                *count = count.saturating_add(1);
            }
        }
        counts
    }

    pub(in crate::game) fn update(&mut self, now: Instant) -> Result<Option<Phase>, String> {
        let phase = match self.round {
            Round::Waiting => Phase::Waiting,
            Round::Voting(end) if now < end => {
                let remaining = end.duration_since(now);
                Phase::Voting(
                    remaining
                        .as_secs()
                        .saturating_add(u64::from(remaining.subsec_nanos() != 0)),
                )
            }
            Round::Voting(_) => {
                let index = winner(&self.totals())?;
                self.round = Round::Won {
                    index,
                    announced: now,
                };
                Phase::Winner(index)
            }
            Round::Won {
                index,
                announced: _,
            } => Phase::Winner(index),
        };
        Ok((self.last_phase.replace(phase) != Some(phase)).then_some(phase))
    }

    pub(in crate::game) fn snapshot(&self, phase: Phase, connection: u64) -> Option<Snapshot> {
        let (me, player) = self
            .players
            .iter()
            .enumerate()
            .find(|(_, p)| p.connection == connection)?;
        Some(Snapshot {
            phase,
            me,
            mine: player.vote,
            players: self
                .players
                .iter()
                .map(|p| p.name.as_str().to_owned())
                .collect(),
            totals: self.totals(),
        })
    }

    pub(in crate::game) fn destination(&self, now: Instant) -> Option<&SourceMap> {
        match self.round {
            Round::Won { index, announced } if now.duration_since(announced) >= ANNOUNCEMENT => {
                self.maps.get(index)
            }
            Round::Waiting
            | Round::Voting(_)
            | Round::Won {
                index: _,
                announced: _,
            } => None,
        }
    }
}

fn winner(counts: &[u8]) -> Result<usize, String> {
    let highest = counts.iter().max().ok_or("Missing lobby maps")?;
    let mut tied = counts.iter().enumerate().filter(|(_, n)| *n == highest);
    let size = std::num::NonZeroUsize::new(tied.clone().count()).ok_or("Missing lobby winner")?;
    // Reject the incomplete bucket so even a three-way tie is exactly uniform.
    let mut draw = 0;
    if size.get() > 1 {
        loop {
            let mut byte = [0_u8];
            getrandom::fill(&mut byte).map_err(|e| e.to_string())?;
            let [value] = byte;
            let sample = usize::from(value);
            if sample < 256_usize.saturating_sub(256_usize % size) {
                draw = sample % size;
                break;
            }
        }
    }
    tied.nth(draw)
        .map(|(i, _)| i)
        .ok_or_else(|| "Missing lobby winner".into())
}
