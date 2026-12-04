//! IPv4 discovery and the in-process LAN listening endpoint.

use super::PlayerName;
use super::protocol::{
    Invitation, LocalGame, PACKET_BYTES, decode_offer, decode_probe, encode_offer, encode_probe,
};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{collections::VecDeque, io};

// Administratively scoped IPv4 multicast with a one-hop TTL.
const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 77, 31);
const DISCOVERY_PORT: u16 = 48172;
const DISCOVERY_ADDR: SocketAddrV4 = SocketAddrV4::new(GROUP, DISCOVERY_PORT);
const PACKETS_PER_POLL: usize = 16;
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const SEARCH_INTERVAL: Duration = Duration::from_millis(500);
const SEARCH_DURATION: Duration = Duration::from_secs(2);
const MAX_RESULTS: usize = 32;
const MAX_INVITATIONS: usize = 64;
const INVITATION_TTL: Duration = Duration::from_secs(90);

#[cfg(test)]
#[path = "../tests/multiplayer_invitations.rs"]
mod tests;

struct Ticket {
    source: Ipv4Addr,
    token: u64,
    invitation: Invitation,
    issued: Instant,
}

#[derive(Default)]
struct Tickets(VecDeque<Ticket>);

impl Tickets {
    fn expire(&mut self, now: Instant) {
        self.0
            .retain(|ticket| now.saturating_duration_since(ticket.issued) < INVITATION_TTL);
    }

    fn issue(&mut self, source: Ipv4Addr, token: u64, now: Instant) -> io::Result<Invitation> {
        self.expire(now);
        if let Some(ticket) = self
            .0
            .iter()
            .find(|ticket| ticket.source == source && ticket.token == token)
        {
            return Ok(ticket.invitation);
        }
        if self.0.len() >= MAX_INVITATIONS {
            let _expired = self.0.pop_front();
        }
        let mut invitation = [0; 16];
        getrandom::fill(&mut invitation).map_err(io::Error::other)?;
        self.0.push_back(Ticket {
            source,
            token,
            invitation,
            issued: now,
        });
        Ok(invitation)
    }

    fn claim(&mut self, source: Ipv4Addr, invitation: Invitation, now: Instant) -> bool {
        self.expire(now);
        let found = self
            .0
            .iter()
            .position(|ticket| ticket.source == source && ticket.invitation == invitation);
        found.and_then(|index| self.0.remove(index)).is_some()
    }
}

pub(super) struct Incoming {
    stream: TcpStream,
    source: Ipv4Addr,
    tickets: Arc<Mutex<Tickets>>,
}

impl Incoming {
    pub(super) fn stream(&self) -> io::Result<TcpStream> {
        self.stream.try_clone()
    }

    pub(super) fn claim(&self, invitation: Invitation) -> bool {
        let Ok(mut tickets) = self.tickets.lock() else {
            return false;
        };
        tickets.claim(self.source, invitation, Instant::now())
    }
}

pub(in crate::game) struct Host {
    probes: UdpSocket,
    responses: UdpSocket,
    listener: TcpListener,
    game: LocalGame,
    last_poll: Option<Instant>,
    tickets: Arc<Mutex<Tickets>>,
}

impl Host {
    pub(in crate::game) fn open(player: &PlayerName, map: &str) -> io::Result<Self> {
        let ip = lan_interface()?;
        let local = SocketAddrV4::new(ip, 0);
        let listener = TcpListener::bind(local)?;
        listener.set_nonblocking(true)?;
        listener.set_ttl(1)?;

        let probes = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT))?;
        probes.join_multicast_v4(&GROUP, &ip)?;
        probes.set_nonblocking(true)?;
        let responses = UdpSocket::bind(local)?;
        responses.set_nonblocking(true)?;
        responses.set_ttl(1)?;

        let endpoint = SocketAddrV4::new(ip, listener.local_addr()?.port());
        Ok(Self {
            probes,
            responses,
            listener,
            game: LocalGame::new(endpoint, player, map),
            last_poll: None,
            tickets: Arc::default(),
        })
    }

    pub(in crate::game) fn update_description(&mut self, player: &PlayerName, map: &str) {
        self.game.update(player, map);
    }

    pub(super) fn poll(&mut self, now: Instant, available: bool) -> io::Result<Option<Incoming>> {
        if !poll_due(&mut self.last_poll, now, POLL_INTERVAL) {
            return Ok(None);
        }
        self.poll_probes(now, available)?;
        self.poll_incoming(now, available)
    }

    fn poll_probes(&self, now: Instant, available: bool) -> io::Result<()> {
        for _ in 0..PACKETS_PER_POLL {
            let mut packet = [0; PACKET_BYTES.saturating_add(1)];
            match self.probes.recv_from(&mut packet) {
                Ok((PACKET_BYTES, SocketAddr::V4(source))) if available && is_lan(*source.ip()) => {
                    if let Some(token) = packet.get(..PACKET_BYTES).and_then(decode_probe) {
                        let invitation = self
                            .tickets
                            .lock()
                            .map_err(|error| io::Error::other(error.to_string()))?
                            .issue(*source.ip(), token, now)?;
                        // A bad or unreachable peer must not shut down the host.
                        drop(
                            self.responses
                                .send_to(&encode_offer(token, &self.game, invitation), source),
                        );
                    }
                }
                Ok(_) => {}
                Err(error) if ignored_datagram(&error) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn poll_incoming(&self, now: Instant, available: bool) -> io::Result<Option<Incoming>> {
        for _ in 0..PACKETS_PER_POLL {
            match self.listener.accept() {
                Ok((stream, SocketAddr::V4(peer))) if available && is_lan(*peer.ip()) => {
                    let mut tickets = self
                        .tickets
                        .lock()
                        .map_err(|error| io::Error::other(error.to_string()))?;
                    tickets.expire(now);
                    if tickets.0.iter().any(|ticket| ticket.source == *peer.ip()) {
                        return Ok(Some(Incoming {
                            stream,
                            source: *peer.ip(),
                            tickets: Arc::clone(&self.tickets),
                        }));
                    }
                }
                Ok((stream, _)) => drop(stream),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
                    ) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }
}

pub(in crate::game) struct Discovery {
    socket: UdpSocket,
    token: u64,
    started: Instant,
    last_probe: Option<Instant>,
    last_poll: Option<Instant>,
}

impl Discovery {
    pub(in crate::game) fn start(now: Instant) -> io::Result<Self> {
        let socket = UdpSocket::bind((lan_interface()?, 0))?;
        socket.set_multicast_ttl_v4(1)?;
        socket.set_nonblocking(true)?;
        let token = getrandom::u64().map_err(io::Error::other)?;
        let _sent = socket.send_to(&encode_probe(token), DISCOVERY_ADDR)?;
        Ok(Self {
            socket,
            token,
            started: now,
            last_probe: Some(now),
            last_poll: None,
        })
    }

    /// Adds valid game offers in arrival order and returns whether search is active.
    pub(in crate::game) fn poll(
        &mut self,
        now: Instant,
        games: &mut Vec<LocalGame>,
    ) -> io::Result<bool> {
        let active = now.saturating_duration_since(self.started) < SEARCH_DURATION;
        if active && !poll_due(&mut self.last_poll, now, POLL_INTERVAL) {
            return Ok(true);
        }
        for _ in 0..PACKETS_PER_POLL {
            let mut packet = [0; PACKET_BYTES.saturating_add(1)];
            match self.socket.recv_from(&mut packet) {
                Ok((PACKET_BYTES, SocketAddr::V4(source))) if is_lan(*source.ip()) => {
                    let offer = packet
                        .get(..PACKET_BYTES)
                        .and_then(|bytes| decode_offer(bytes, self.token, *source.ip()));
                    if let Some(game) = offer {
                        if let Some(entry) = games
                            .iter_mut()
                            .find(|entry| entry.endpoint == game.endpoint)
                        {
                            *entry = game;
                        } else if games.len() < MAX_RESULTS {
                            games.push(game);
                        }
                    }
                }
                Ok(_) => {}
                Err(error) if ignored_datagram(&error) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        if active && poll_due(&mut self.last_probe, now, SEARCH_INTERVAL) {
            match self
                .socket
                .send_to(&encode_probe(self.token), DISCOVERY_ADDR)
            {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        Ok(active)
    }
}

fn poll_due(last: &mut Option<Instant>, now: Instant, interval: Duration) -> bool {
    if last.is_some_and(|previous| now.saturating_duration_since(previous) < interval) {
        return false;
    }
    *last = Some(now);
    true
}

fn lan_interface() -> io::Result<Ipv4Addr> {
    // UDP connect selects an interface from the multicast route without
    // transmitting. Only addresses usable on private IPv4 LANs qualify.
    let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    route.connect(DISCOVERY_ADDR)?;
    if let SocketAddr::V4(local) = route.local_addr()? {
        let ip = *local.ip();
        if is_lan(ip) {
            return Ok(ip);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AddrNotAvailable,
        "connect to a private IPv4 local network and try again",
    ))
}

const fn is_lan(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

fn ignored_datagram(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Interrupted
        // Winsock discards an oversized datagram and returns WSAEMSGSIZE.
        || (cfg!(windows) && error.raw_os_error() == Some(10040))
}
