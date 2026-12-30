//! Link admission and binding. A connection can request only a use from its
//! own current visit. The game thread samples the host clock before acting.

use super::{Duration, FrameLoop, Instant, pose};
use crate::engine::{game_mode, loader::LoadedLevel, physics::ItemWorld};
use crate::game::Game;
use crate::game::multiplayer::{
    Command, PeerPose, Role, Session,
    prop_hunt::{Arena, Intent, Visitor},
    shared_world::Delivery,
};
use std::num::NonZeroU64;

fn arena<'a>(
    game: &'a Game,
    items: &'a ItemWorld,
    loaded: &'a LoadedLevel,
    walk_speed: f32,
) -> Result<Arena<'a>, String> {
    let (rules, starts) =
        game_mode::prop_hunt(&loaded.level).ok_or("Missing Prop Hunt team starts")?;
    let forms = loaded
        .prop_hunt
        .as_deref()
        .ok_or("Missing Prop Hunt models")?;
    Ok(Arena {
        game,
        items,
        forms,
        starts,
        rules,
        walk_speed,
    })
}

fn admitted(member: &str, session: &Session, delivery: &Delivery) -> Option<Visitor> {
    let epoch = delivery.here(member)?;
    if session.stopping()
        || session.role() != Role::Host
        || delivery.connection == 0
        || !session.peer_visit()?.matches(member, epoch)
    {
        return None;
    }
    Some(Visitor {
        connection: delivery.connection,
        epoch,
    })
}

impl FrameLoop<'_> {
    pub(super) fn advance_hunt_host(&mut self) -> Result<(), String> {
        let Some(loaded) = self.current_level.as_ref() else {
            return Ok(());
        };
        let arena = arena(
            self.game,
            &self.items.world,
            loaded,
            self.game.walk_speed(self.settings),
        )?;
        let member = &loaded.entry.id;
        let now = Instant::now();
        let local = Visitor::default();
        let net = &mut self.multiplayer;
        let mut viewers = Vec::with_capacity(3);
        let mut visitors = Vec::with_capacity(arena.starts.capacity());
        visitors.push(local);
        let state = &mut net.hunt;
        let links = std::iter::once((&net.session, &net.world.delivery, &net.presence)).chain(
            net.others
                .iter()
                .map(|link| (&link.session, &link.delivery, &link.presence)),
        );
        for (connection, delivery, presence) in links {
            let Some(session) = connection else { continue };
            let Some(visitor) = admitted(member, session, delivery) else {
                continue;
            };
            let revision = self
                .checkpoints
                .live_revision
                .as_ref()
                .ok_or("Shared map revision unavailable")?;
            if !presence.matches_world(&loaded.entry.path, revision) {
                return Err("Prop Hunt ended because the shared package changed".into());
            }
            // A guest gets a covered lobby snapshot while finishing its initial
            // world sync. Only a live pose after that gate can enter a round.
            let sample = session.peer_pose(member);
            if state
                .host
                .participates(&arena, visitor, sample.as_ref(), now)
            {
                visitors.push(visitor);
            }
            viewers.push((session, visitor, sample.is_some()));
        }
        // A participant starts publishing poses only after applying the
        // ordinary level snapshot. The round never advances those mechanisms.
        state.awaiting_initial_scene = viewers.iter().any(|(_, _, ready)| !ready);
        state.host.tick(&arena, &visitors, now)?;
        let frame = state.host.snapshot(local, now);
        if state
            .sent
            .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(50))
            || state.frame.phase != frame.phase
        {
            for (session, visitor, _) in viewers {
                session.share_hunt(member, visitor.epoch, state.host.snapshot(visitor, now));
            }
            state.sent = Some(now);
        }
        self.apply_hunt_state(frame)
    }

    pub(in crate::game::app) fn receive_prop_hunt_use(
        &mut self,
        member: &str,
        epoch: u32,
        intent: Intent,
        sample: &PeerPose,
    ) {
        if self.shared_role() != Some(Role::Host)
            || self.shared_live_member() != Some(member)
            || self.load_intent.is_some()
            || sample.member != member
        {
            return;
        }
        let (Some(session), Some(loaded), Some(revision)) = (
            &self.multiplayer.session,
            self.current_level.as_ref(),
            self.checkpoints.live_revision.as_ref(),
        ) else {
            return;
        };
        let Some(visitor) = admitted(member, session, &self.multiplayer.world.delivery) else {
            return;
        };
        if epoch != visitor.epoch
            || !self
                .multiplayer
                .presence
                .matches_world(&loaded.entry.path, revision)
        {
            return;
        }
        let Ok(arena) = arena(
            self.game,
            &self.items.world,
            loaded,
            self.game.walk_speed(self.settings),
        ) else {
            return;
        };
        let host = &mut self.multiplayer.hunt.host;
        if host.token() == intent.token.get() && host.motion(&arena, visitor, sample) {
            host.act(&arena, visitor, intent.token.get(), Instant::now());
        }
    }

    pub(super) fn accept_local_hunt_motion(&mut self) -> Result<bool, String> {
        let Some(loaded) = self.current_level.as_ref() else {
            return Ok(false);
        };
        let arena = arena(
            self.game,
            &self.items.world,
            loaded,
            self.game.walk_speed(self.settings),
        )?;
        Ok(self.multiplayer.hunt.host.move_player(
            &arena,
            Visitor::default(),
            pose(self.game),
            Instant::now(),
        ))
    }

    pub(in crate::game::app) fn prop_hunt_use(&mut self) -> bool {
        if !self.prop_hunt_active() {
            return false;
        }
        if self.prop_hunt_locked() {
            return true;
        }
        if let Err(error) = self.hunt_action() {
            self.hunt_problem(error);
        }
        true
    }

    fn hunt_action(&mut self) -> Result<(), String> {
        let Some(loaded) = self.current_level.as_ref() else {
            return Ok(());
        };
        let Some(token) = NonZeroU64::new(self.multiplayer.hunt.frame.token()) else {
            return Ok(());
        };
        match self.shared_role() {
            Some(Role::Host) => {
                let arena = arena(
                    self.game,
                    &self.items.world,
                    loaded,
                    self.game.walk_speed(self.settings),
                )?;
                let host = &mut self.multiplayer.hunt.host;
                let now = Instant::now();
                let local = Visitor::default();
                if host.move_player(&arena, local, pose(self.game), now) {
                    host.act(&arena, local, token.get(), now);
                    let frame = host.snapshot(local, now);
                    self.apply_hunt_state(frame)?;
                }
            }
            Some(Role::Guest) if self.multiplayer.world.guest_can_play() => {
                let sequence = self
                    .multiplayer
                    .hunt
                    .sequence
                    .checked_add(1)
                    .and_then(NonZeroU64::new)
                    .ok_or("Prop Hunt interaction limit reached")?;
                self.multiplayer.hunt.sequence = sequence.get();
                self.session_request(Command::HuntUse {
                    member: loaded.entry.id.clone(),
                    intent: Intent { sequence, token },
                    pose: pose(self.game),
                })?;
            }
            _ => {}
        }
        Ok(())
    }
}
