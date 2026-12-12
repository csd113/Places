//! Local multiplayer identity and session discovery.

mod computer_name;
mod discovery;
pub(super) mod horde;
mod package;
mod play;
mod presence;
mod protocol;
pub(super) mod scene;
mod session;
pub(super) mod shared_world;
mod sight;
mod transport;
mod wave;

pub(super) use discovery::{Discovery, Host};
pub(super) use package::{DownloadRetention, ReadyPackage};
pub(super) use play::{ChatText, PeerPose, Pose};
pub(super) use presence::{MODEL as PEER_CHARACTER, Presence, RegroupRequest, roster_key};
pub(super) use protocol::{Availability, LocalGame};
pub(super) use session::{Command, EndReason, Role, Session, SessionEvent};
pub(super) use sight::MemberSight;
pub(super) use transport::PackageOffer;

use super::player_colour::PlayerColour;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) const CHAT_KEY: sdl3::keyboard::Keycode = sdl3::keyboard::Keycode::T;

pub(super) const INITIAL_WORLD_TIMEOUT: Duration = Duration::from_secs(60);

/// App-level LAN lifecycle. Socket and worker state live in `LocalMultiplayer`
/// as `host`, `session`, and `join`; the menu only displays this derived state.
#[derive(Clone, Debug, Default)]
pub(super) enum LanLifecycle {
    #[default]
    Closed,
    HostOpen,
    Hosting(PlayerName),
    GuestJoining,
    Guest(PlayerName),
    Stopped(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JoinPhase {
    Connecting,
    Consent,
    Downloading,
    Verifying,
    Loading,
    AwaitingWorld,
    Playing,
}

pub(super) struct LocalJoin {
    pub(super) phase: JoinPhase,
    pub(super) world_deadline: Option<Instant>,
}

impl LocalJoin {
    pub(super) const fn new(phase: JoinPhase) -> Self {
        Self {
            phase,
            world_deadline: None,
        }
    }
}

pub(super) struct MemberPreparation {
    pub(super) member: String,
    pub(super) epoch: u32,
    pub(super) revision: crate::engine::package::world::PackageRevision,
    pub(super) session: Arc<std::sync::atomic::AtomicBool>,
    pub(super) cancelled: Arc<std::sync::atomic::AtomicBool>,
    pub(super) result:
        std::sync::mpsc::Receiver<Result<(Arc<MemberSight>, shared_world::MemberWorld), String>>,
}

impl MemberPreparation {
    pub(super) fn start(
        source: package::SourceMap,
        member: String,
        epoch: u32,
        session: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Self, String> {
        let worker_member = member.clone();
        let revision = source.revision.clone();
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let budget = crate::engine::resources::DecodeBudget::new(Arc::clone(&cancelled));
        let (send, result) = std::sync::mpsc::sync_channel(1);
        let _worker = std::thread::Builder::new()
            .name("places-lan-member".into())
            .spawn(move || {
                let _budget = crate::engine::resources::enter(Some(budget));
                let prepared = (|| {
                    crate::engine::resources::checkpoint()?;
                    let opened = source
                        .revision
                        .open_related_level(&source.entry.path, &worker_member)?;
                    if worker_member != source.entry.id
                        && crate::engine::level::zombie_horde::enabled(&opened.level)
                    {
                        return Err("Join the host directly on the Zombie Horde map".into());
                    }
                    crate::engine::resources::checkpoint()?;
                    let (lighting, targets) =
                        crate::engine::entities::SharedLighting::inspect_interactions(
                            &opened.level,
                        );
                    let sight = MemberSight::prepare(&opened.level, &lighting, targets)?;
                    let layout = shared_world::MemberWorld::new(&opened.level, lighting)?;
                    Ok((Arc::new(sight), layout))
                })();
                drop(send.send(prepared));
            })
            .map_err(|error| format!("Could not start shared map preparation: {error}"))?;
        Ok(Self {
            member,
            epoch,
            revision,
            session,
            cancelled,
            result,
        })
    }
}

pub(super) struct LocalMultiplayer {
    install_location: Result<crate::engine::package::archive::InstallLocation, String>,
    pub(super) lifecycle: LanLifecycle,
    pub(super) join: Option<LocalJoin>,
    pub(super) host: Option<Host>,
    pub(super) discovery: Option<Discovery>,
    pub(super) session: Option<Session>,
    pub(super) pending_join: Option<(u64, ReadyPackage)>,
    pub(super) joined_archive: Option<JoinedArchive>,
    pub(super) end_notice: Option<(u64, String, bool)>,
    pub(super) end_notice_pending: Option<(String, bool)>,
    pub(super) presence: Presence,
    pub(super) member_sights: VecDeque<(
        String,
        crate::engine::package::world::PackageRevision,
        Arc<MemberSight>,
    )>,
    pub(super) member_preparation: Option<MemberPreparation>,
    pub(super) pending_member: Option<(String, u32)>,
    pub(super) world: shared_world::SharedWorld,
    pub(super) remote_scene: Option<scene::RemoteScene>,
    pub(super) last_scene: Option<std::time::Instant>,
    pub(super) horde_scene: Option<horde::Scene>,
    pub(super) horde_scene_visit: Option<(String, u32)>,
    pub(super) horde_intent_sequence: u64,
    pub(super) horde_pending_ammo: u64,
    pub(super) horde_actions: std::collections::VecDeque<(String, u32, horde::Intent)>,
}

pub(super) struct JoinedArchive {
    pub(super) path: std::path::PathBuf,
    pub(super) temporary: Option<std::sync::Arc<crate::engine::package::archive::SessionArchive>>,
}

impl LocalMultiplayer {
    pub(super) fn publish_action(&mut self) {
        if self.world.expedite_action() {
            self.last_scene = None;
        }
    }

    pub(super) fn active_temporary(
        &self,
    ) -> Option<&std::sync::Arc<crate::engine::package::archive::SessionArchive>> {
        self.joined_archive
            .as_ref()
            .and_then(|archive| archive.temporary.as_ref())
    }

    pub(super) fn temporary_for(
        &self,
        path: &std::path::Path,
    ) -> Option<std::sync::Arc<crate::engine::package::archive::SessionArchive>> {
        self.joined_archive
            .as_ref()
            .filter(|archive| archive.path == path)
            .and_then(|archive| archive.temporary.clone())
    }
    pub(super) fn new() -> Self {
        let install_location = crate::engine::paths::user().and_then(|storage| {
            crate::engine::package::archive::InstallLocation::capture(
                &storage.levels(),
                crate::engine::paths::assets()?,
            )
        });
        Self {
            install_location,
            lifecycle: LanLifecycle::Closed,
            join: None,
            host: None,
            discovery: None,
            session: None,
            pending_join: None,
            joined_archive: None,
            end_notice: None,
            end_notice_pending: None,
            presence: Presence::default(),
            member_sights: VecDeque::new(),
            member_preparation: None,
            pending_member: None,
            world: shared_world::SharedWorld::default(),
            remote_scene: None,
            last_scene: None,
            horde_scene: None,
            horde_scene_visit: None,
            horde_intent_sequence: 0,
            horde_pending_ammo: 0,
            horde_actions: std::collections::VecDeque::new(),
        }
    }

    pub(super) fn start_guest(
        &mut self,
        game: LocalGame,
        name: PlayerName,
        colour: PlayerColour,
    ) -> Result<(), String> {
        if self.session.is_some() {
            return Err("The previous local connection is closing. Try again shortly.".into());
        }
        let location = self
            .install_location
            .as_ref()
            .map_err(Clone::clone)?
            .clone();
        self.session = Some(Session::guest(game, name, colour, location)?);
        self.join = Some(LocalJoin::new(JoinPhase::Connecting));
        self.horde_intent_sequence = 0;
        self.horde_pending_ammo = 0;
        Ok(())
    }

    pub(super) fn join_waiting_for_world(&self) -> bool {
        self.join
            .as_ref()
            .is_some_and(|join| join.phase == JoinPhase::AwaitingWorld)
    }

    pub(super) fn poll_host(
        &mut self,
        now: std::time::Instant,
        source: Option<(
            &crate::engine::loader::LevelEntry,
            &crate::engine::package::world::PackageRevision,
            &str,
        )>,
        name: &PlayerName,
        colour: PlayerColour,
    ) -> Result<(), String> {
        let (availability, here) = if self.presence.peer.is_some() {
            let guest_elsewhere = source
                .as_ref()
                .zip(self.session.as_ref().and_then(Session::peer_visit))
                .is_some_and(|((entry, _, _), visit)| !visit.is_here(&entry.id));
            (Availability::Full, guest_elsewhere.then_some(1))
        } else if source.is_none() {
            (Availability::Unavailable, None)
        } else if self.session.is_some() {
            (Availability::Joining, None)
        } else {
            (Availability::Open, None)
        };
        if let Some(host) = &mut self.host
            && let Some(incoming) = host
                .poll(now, availability, here)
                .map_err(|error| error.to_string())?
            && let Some((entry, revision, title)) = source
        {
            let mut offered = entry.clone();
            title.clone_into(&mut offered.name);
            let map = package::SourceMap {
                entry: offered,
                revision: revision.clone(),
            };
            self.session = Some(Session::host(incoming, name.clone(), colour, map)?);
        }
        Ok(())
    }
}

/// A local multiplayer display name supported by the game's UI font.
#[derive(Clone, Debug, Deserialize, Hash, PartialEq, Eq, Serialize)]
#[serde(from = "String")]
pub struct PlayerName(String);

impl PlayerName {
    pub(super) const MAX_BYTES: usize = 24;

    /// Accepts a nonempty name with up to 24 printable ASCII characters.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let name = text.trim_matches(' ');
        (!name.is_empty() && name.len() <= Self::MAX_BYTES && name.chars().all(display_character))
            .then(|| Self(name.to_owned()))
    }

    pub(super) fn append_input(draft: &mut String, text: &str) {
        draft.extend(
            text.chars()
                .filter(|ch| display_character(*ch))
                .take(Self::MAX_BYTES.saturating_sub(draft.len())),
        );
    }

    /// The text shown to other players.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for PlayerName {
    fn default() -> Self {
        Self("Player".into())
    }
}

impl From<String> for PlayerName {
    fn from(value: String) -> Self {
        Self::parse(&value).unwrap_or_default()
    }
}

// The game's UI font only has printable ASCII glyphs.
const fn display_character(ch: char) -> bool {
    ch.is_ascii_graphic() || ch == ' '
}

#[cfg(test)]
#[path = "../tests/multiplayer.rs"]
mod tests;
