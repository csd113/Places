//! Optional phase of the admitted session, before either side opens a transfer.

use super::super::lobby::{Choice, MAX_CHOICES, Phase};
use super::{
    Command, Connection, Control, PREPARE_TIMEOUT, PlayerName, SessionEvent, SourceMap, Worker,
};
use crate::engine::materials::RawImage;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const IDLE: Duration = Duration::from_secs(12);
const PING: Duration = Duration::from_secs(2);

fn deadline(timeout: Duration) -> Result<Instant, String> {
    Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| "Lobby clock overflow".into())
}

impl Worker {
    pub(super) fn host_lobby(
        &self,
        connection: &mut Connection<'_>,
        choices: &[Choice],
        player: PlayerName,
    ) -> Result<Option<SourceMap>, String> {
        connection.set_phase("lobby");
        connection.send(&Control::Ballot {
            choices: choices.to_vec(),
        })?;
        let mut buffer = Vec::new();
        let until = deadline(IDLE)?;
        for image in choices.iter().filter_map(|choice| choice.image.as_ref()) {
            connection.send_data(&image.rgba, &mut buffer, until)?;
        }
        self.emit(SessionEvent::LobbyJoined(player))?;
        connection.use_gameplay_poll();
        let mut contact = deadline(IDLE)?;
        let mut ping = Instant::now();
        let mut announced = false;
        let mut confirmed = false;
        loop {
            if self.leave_requested.load(Ordering::Acquire) {
                connection.send(&Control::Leave)?;
                return Ok(None);
            }
            self.flush_events()?;
            if confirmed {
                if let Ok(command) = self.requests.try_recv() {
                    let Command::Launch(map) = command else {
                        return Err("The host did not confirm the winning map".into());
                    };
                    return Ok(Some(*map));
                }
            } else if !announced && let Ok(command) = self.requests.try_recv() {
                let Command::Lobby(state) = command else {
                    return Err("Unexpected host command during voting".into());
                };
                announced = matches!(state.phase, Phase::Winner(_));
                connection.send(&Control::Lobby { state })?;
            }
            if !announced && ping.elapsed() >= PING {
                connection.send(&Control::Ping)?;
                ping = Instant::now();
            }
            if Instant::now() >= contact {
                return Err("The lobby guest stopped responding".into());
            }
            if let Some(message) = connection.poll_control_until(contact)? {
                contact = deadline(IDLE)?;
                if matches!(message, Control::Leave) {
                    return Ok(None);
                }
                // TCP orders all in-flight votes before this acknowledgement.
                // Only the host's successful world commit can release the offer.
                if confirmed {
                    return Err("Unexpected input after voting closed".into());
                }
                if announced && matches!(message, Control::LobbyDone) {
                    confirmed = true;
                    contact = deadline(PREPARE_TIMEOUT)?;
                    continue;
                }
                if let Control::Vote { index } = message
                    && index < choices.len()
                {
                    if !announced {
                        self.emit(SessionEvent::Vote(index, Instant::now()))?;
                    }
                } else if !matches!(message, Control::Pong) {
                    return Err("Invalid guest lobby message".into());
                }
            }
        }
    }

    pub(super) fn guest_lobby(
        &self,
        connection: &mut Connection<'_>,
        mut choices: Vec<Choice>,
    ) -> Result<Option<(Control, Choice)>, String> {
        connection.set_phase("lobby");
        if !(1..=MAX_CHOICES).contains(&choices.len()) {
            return Err("Invalid number of lobby maps".into());
        }
        let until = deadline(IDLE)?;
        for choice in &mut choices {
            let size = choice.preview_size()?;
            if size > 0 {
                let mut pixels = vec![0; size];
                let bytes = u64::try_from(size).map_err(|error| error.to_string())?;
                if connection.receive_data(&mut pixels, bytes, until)?.len() != size {
                    return Err("Incomplete lobby preview".into());
                }
                choice.image = Some(Arc::new(RawImage::new(
                    choice.width,
                    choice.height(),
                    pixels,
                )));
            }
        }
        let options: Arc<[Choice]> = choices.into();
        self.emit(SessionEvent::Ballot(Arc::clone(&options)))?;
        connection.use_gameplay_poll();
        let mut contact = deadline(IDLE)?;
        let mut previous = Phase::Waiting;
        loop {
            if self.leave_requested.load(Ordering::Acquire) {
                connection.send(&Control::Leave)?;
                return Ok(None);
            }
            self.flush_events()?;
            if let Ok(command) = self.requests.try_recv() {
                let Command::Vote(index) = command else {
                    return Err("Unexpected guest command during voting".into());
                };
                if matches!(previous, Phase::Voting(_)) && index < options.len() {
                    connection.send(&Control::Vote { index })?;
                }
            }
            if Instant::now() >= contact {
                return Err("The lobby host stopped responding".into());
            }
            let Some(message) = connection.poll_control_until(contact)? else {
                continue;
            };
            contact = deadline(IDLE)?;
            if matches!(message, Control::Leave) {
                return Ok(None);
            }
            if let Phase::Winner(index) = previous {
                return Ok(options.get(index).cloned().map(|choice| (message, choice)));
            }
            if matches!(message, Control::Ping) {
                connection.send(&Control::Pong)?;
                continue;
            }
            let Control::Lobby { state } = message else {
                return Err("Unexpected host lobby message".into());
            };
            if !state.valid(options.len()) {
                return Err("Invalid lobby tally".into());
            }
            if let Phase::Voting(last) = previous
                && (state.phase == Phase::Waiting
                    || matches!(state.phase, Phase::Voting(next) if next > last))
            {
                return Err("The lobby countdown changed unexpectedly".into());
            }
            previous = state.phase;
            self.emit(SessionEvent::Lobby(state))?;
            if matches!(previous, Phase::Winner(_)) {
                connection.send(&Control::LobbyDone)?;
                // The offer follows the host's world commit. Keep accepting
                // local cancellation and the host's Leave while it stages.
                connection.set_phase("offer");
                contact = deadline(PREPARE_TIMEOUT)?;
            }
        }
    }
}
