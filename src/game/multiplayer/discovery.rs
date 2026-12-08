//! IPv4 discovery and the in-process LAN listening endpoint.

use super::PlayerName;
use super::protocol::{
    Availability, Invitation, LocalGame, PACKET_BYTES, Probe, decode_offer, decode_probe,
    encode_offer, encode_probe,
};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::ops::Range;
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
const SEARCH_DURATION: Duration = Duration::from_secs(4);
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const NEARBY_DELAY: Duration = Duration::from_secs(1);
const NEARBY_INTERVAL: Duration = Duration::from_millis(100);
const NEARBY_BATCH: usize = 16;
const NEARBY_ATTEMPTS: u8 = 3;
const SAMPLE_AGE: Duration = Duration::from_secs(3);
const STALE_AGE: Duration = Duration::from_secs(6);
const REMOVE_AGE: Duration = Duration::from_secs(12);
// Retain both the multicast samples and a full paced nearby pass.
const RECENT_PROBES: usize = 32;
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
        if invitation == [0; 16] {
            return Err(io::Error::other("The LAN invitation was empty"));
        }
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
    pub(super) fn into_parts(self) -> (TcpStream, IncomingClaim) {
        (
            self.stream,
            IncomingClaim {
                source: self.source,
                tickets: self.tickets,
            },
        )
    }
}

pub(super) struct IncomingClaim {
    source: Ipv4Addr,
    tickets: Arc<Mutex<Tickets>>,
}

impl IncomingClaim {
    pub(super) fn claim(&self, invitation: Invitation) -> bool {
        let Ok(mut tickets) = self.tickets.lock() else {
            return false;
        };
        tickets.claim(self.source, invitation, Instant::now())
    }
}

pub(in crate::game) struct Host {
    probes: UdpSocket,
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
        probes.set_ttl(1)?;
        probes.set_nonblocking(true)?;

        let endpoint = SocketAddrV4::new(ip, listener.local_addr()?.port());
        let mut game = LocalGame::new(endpoint, player, map);
        game.computer = super::computer_name::local();
        Ok(Self {
            probes,
            listener,
            game,
            last_poll: None,
            tickets: Arc::default(),
        })
    }

    pub(in crate::game) fn update_description(&mut self, player: &PlayerName, map: &str) {
        self.game.update(player, map);
    }

    pub(super) fn poll(
        &mut self,
        now: Instant,
        availability: Availability,
        here: Option<u8>,
    ) -> io::Result<Option<Incoming>> {
        if !poll_due(&mut self.last_poll, now, POLL_INTERVAL) {
            return Ok(None);
        }
        self.game.availability = availability;
        self.game.here = here;
        self.poll_probes(now)?;
        self.poll_incoming(now, availability == Availability::Open)
    }

    fn poll_probes(&self, now: Instant) -> io::Result<()> {
        for _ in 0..PACKETS_PER_POLL {
            let mut packet = [0; PACKET_BYTES.saturating_add(1)];
            match self.probes.recv_from(&mut packet) {
                Ok((PACKET_BYTES, SocketAddr::V4(source))) if is_lan(*source.ip()) => {
                    if let Some(probe) = packet.get(..PACKET_BYTES).and_then(decode_probe) {
                        let invitation = if self.game.availability == Availability::Open {
                            Some(
                                self.tickets
                                    .lock()
                                    .map_err(|error| io::Error::other(error.to_string()))?
                                    .issue(*source.ip(), probe.search, now)?,
                            )
                        } else {
                            None
                        };
                        // Reply from the port the guest contacted so the guest's
                        // firewall can recognize the reply to a directed probe.
                        // A bad or unreachable peer must not shut down the host.
                        drop(
                            self.probes
                                .send_to(&encode_offer(probe, &self.game, invitation), source),
                        );
                    }
                }
                Ok(_) => {}
                Err(error) if ignored_datagram(&error) || ignored_unicast_error(&error) => {}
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

struct Observation {
    endpoint: SocketAddrV4,
    sample: u64,
    received: Instant,
    times: VecDeque<(Instant, u16)>,
}

impl Observation {
    fn record(&mut self, sample: u64, sent: Instant, received: Instant) -> u16 {
        self.times
            .retain(|(when, _)| received.saturating_duration_since(*when) < STALE_AGE);
        if self.times.len() >= 3 {
            let _oldest = self.times.pop_front();
        }
        self.sample = sample;
        self.received = received;
        let elapsed = received.saturating_duration_since(sent).as_millis();
        self.times
            .push_back((received, u16::try_from(elapsed).unwrap_or(u16::MAX)));
        let mut times = [0; 3];
        for (slot, (_, time)) in times.iter_mut().zip(&self.times) {
            *slot = *time;
        }
        let filled = times.get_mut(..self.times.len()).unwrap_or_default();
        filled.sort_unstable();
        filled.get(filled.len() / 2).copied().unwrap_or(0)
    }
}

struct Nearby {
    hosts: Range<u32>,
    remaining: Range<u32>,
    own: u32,
    retry: Option<(Ipv4Addr, u8)>,
}

impl Nearby {
    fn for_interface(ip: Ipv4Addr) -> Option<Self> {
        if_addrs::get_if_addrs()
            .ok()?
            .into_iter()
            .find_map(|iface| {
                if !iface.is_oper_up() || iface.is_p2p() {
                    return None;
                }
                let if_addrs::IfAddr::V4(address) = iface.addr else {
                    return None;
                };
                (address.ip == ip)
                    .then(|| Self::new(ip, address.netmask))
                    .flatten()
            })
    }

    fn new(ip: Ipv4Addr, netmask: Ipv4Addr) -> Option<Self> {
        let host_bits = !netmask.to_bits();
        // Only a contiguous /24 through /30, never a guessed /24 or large VPN subnet.
        if !is_lan(ip)
            || !(3..=255).contains(&host_bits)
            || !host_bits.saturating_add(1).is_power_of_two()
        {
            return None;
        }
        let own = ip.to_bits();
        let network = own & !host_bits;
        let hosts = network.saturating_add(1)..(network | host_bits);
        hosts.contains(&own).then(|| Self {
            remaining: hosts.clone(),
            hosts,
            own,
            retry: None,
        })
    }

    fn contains_peer(&self, ip: Ipv4Addr) -> bool {
        let address = ip.to_bits();
        address != self.own && self.hosts.contains(&address)
    }

    fn addresses(&mut self) -> impl Iterator<Item = Ipv4Addr> + '_ {
        let own = self.own;
        self.remaining
            .by_ref()
            .filter(move |address| *address != own)
            .map(Ipv4Addr::from)
    }

    fn has_work(&self) -> bool {
        self.retry.is_some() || !self.remaining.is_empty()
    }

    fn next_attempt(&mut self) -> Option<(Ipv4Addr, u8)> {
        self.retry
            .take()
            .or_else(|| self.addresses().next().map(|peer| (peer, 1)))
    }

    fn retry_send(&mut self, peer: Ipv4Addr, attempt: u8, error: &io::Error) {
        if attempt < NEARBY_ATTEMPTS
            && (ignored_unicast_error(error)
                || matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ))
        {
            self.retry = Some((peer, attempt.saturating_add(1)));
        }
    }
}

pub(in crate::game) struct Discovery {
    socket: UdpSocket,
    nearby: Option<Nearby>,
    search: u64,
    next_sample: u64,
    pending: VecDeque<(u64, Instant)>,
    observed: Vec<Observation>,
    started: Instant,
    last_probe: Option<Instant>,
    last_nearby_probe: Option<Instant>,
    last_poll: Option<Instant>,
}

impl Discovery {
    pub(in crate::game) fn start(now: Instant) -> io::Result<Self> {
        let ip = lan_interface()?;
        let socket = UdpSocket::bind((ip, 0))?;
        socket.set_multicast_ttl_v4(1)?;
        socket.set_ttl(1)?;
        socket.set_nonblocking(true)?;
        let mut discovery = Self {
            socket,
            nearby: Nearby::for_interface(ip),
            search: getrandom::u64().map_err(io::Error::other)?,
            next_sample: 0,
            pending: VecDeque::with_capacity(RECENT_PROBES),
            observed: Vec::with_capacity(MAX_RESULTS),
            started: now,
            last_probe: Some(now),
            last_nearby_probe: None,
            last_poll: None,
        };
        if let Err(error) = discovery.send_probe() {
            crate::engine::logging::warn_once(
                "multiplayer-discovery-send",
                format!("[multiplayer] LAN discovery multicast send failed: {error}"),
            );
        }
        Ok(discovery)
    }

    fn send_probe(&mut self) -> io::Result<()> {
        let probe = self.next_probe();
        let packet = encode_probe(probe);
        let sent = Instant::now();
        let multicast = self.socket.send_to(&packet, DISCOVERY_ADDR);
        if let Some(nearby) = &self.nearby {
            // Refresh a previously validated local host directly even if
            // subsequent multicast packets never reach it.
            let mut peers: Vec<_> = self
                .observed
                .iter()
                .map(|offer| *offer.endpoint.ip())
                .filter(|peer| nearby.contains_peer(*peer))
                .collect();
            peers.sort_unstable();
            peers.dedup();
            for peer in peers {
                drop(self.socket.send_to(&packet, (peer, DISCOVERY_PORT)));
            }
        }
        self.remember_probe(probe, sent);
        multicast.map(|_| ())
    }

    const fn next_probe(&self) -> Probe {
        Probe {
            search: self.search,
            sample: self.next_sample,
        }
    }

    fn remember_probe(&mut self, probe: Probe, sent: Instant) {
        self.next_sample = self.next_sample.saturating_add(1);
        if self.pending.len() >= RECENT_PROBES {
            let _oldest = self.pending.pop_front();
        }
        self.pending.push_back((probe.sample, sent));
    }

    fn probe_nearby(&mut self, now: Instant, joinable: bool) {
        // One paced pass per user-started search, and only after multicast
        // hasn't found a joinable game. Reuse the same versioned probe and checks.
        if now.saturating_duration_since(self.started) < NEARBY_DELAY
            || (joinable && self.last_nearby_probe.is_none())
        {
            return;
        }
        let probe = self.next_probe();
        let Some(nearby) = &mut self.nearby else {
            return;
        };
        if !nearby.has_work() || !poll_due(&mut self.last_nearby_probe, now, NEARBY_INTERVAL) {
            return;
        }
        let packet = encode_probe(probe);
        let sent = Instant::now();
        for _ in 0..NEARBY_BATCH {
            let Some((peer, attempt)) = nearby.next_attempt() else {
                break;
            };
            if let Err(error) = self.socket.send_to(&packet, (peer, DISCOVERY_PORT)) {
                // Winsock may report an earlier datagram's port-unreachable on
                // this send, before the newly selected peer gets its probe.
                nearby.retry_send(peer, attempt, &error);
                if error.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
            }
        }
        self.remember_probe(probe, sent);
    }

    /// Keeps bounded, live offers up to date while the browser is open.
    pub(in crate::game) fn poll(
        &mut self,
        now: Instant,
        games: &mut Vec<LocalGame>,
    ) -> io::Result<bool> {
        let fast = now.saturating_duration_since(self.started) < SEARCH_DURATION;
        if !poll_due(&mut self.last_poll, now, POLL_INTERVAL) {
            return Ok(fast || self.nearby_in_progress());
        }
        self.receive_offers(games)?;
        self.expire(now, games);
        let interval = if fast {
            SEARCH_INTERVAL
        } else {
            REFRESH_INTERVAL
        };
        if poll_due(&mut self.last_probe, now, interval)
            && let Err(error) = self.send_probe()
            && !ignored_unicast_error(&error)
            && error.kind() != io::ErrorKind::WouldBlock
        {
            crate::engine::logging::warn_once(
                "multiplayer-discovery-send",
                format!("[multiplayer] LAN discovery probe failed: {error}; trying direct probes"),
            );
        }
        self.probe_nearby(now, games.iter().any(LocalGame::joinable));
        Ok(fast || self.nearby_in_progress())
    }

    fn nearby_in_progress(&self) -> bool {
        self.last_nearby_probe.is_some() && self.nearby.as_ref().is_some_and(Nearby::has_work)
    }

    fn receive_offers(&mut self, games: &mut Vec<LocalGame>) -> io::Result<()> {
        for _ in 0..PACKETS_PER_POLL {
            let mut packet = [0; PACKET_BYTES.saturating_add(1)];
            match self.socket.recv_from(&mut packet) {
                Ok((PACKET_BYTES, SocketAddr::V4(source))) if is_lan(*source.ip()) => {
                    if let Some((sample, offer)) = packet
                        .get(..PACKET_BYTES)
                        .and_then(|bytes| decode_offer(bytes, self.search, *source.ip()))
                    {
                        self.record_offer(games, offer, sample, Instant::now());
                    }
                }
                Ok(_) => {}
                Err(error) if ignored_datagram(&error) || ignored_unicast_error(&error) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn record_offer(
        &mut self,
        games: &mut Vec<LocalGame>,
        mut game: LocalGame,
        sample: u64,
        now: Instant,
    ) {
        let Some((_, sent)) = self.pending.iter().find(|(known, time)| {
            *known == sample && now.saturating_duration_since(*time) <= SAMPLE_AGE
        }) else {
            return;
        };
        if let Some(observation) = self
            .observed
            .iter_mut()
            .find(|offer| offer.endpoint == game.endpoint)
        {
            if sample <= observation.sample {
                return;
            }
            game.latency_ms = Some(observation.record(sample, *sent, now));
            if let Some(entry) = games
                .iter_mut()
                .find(|entry| entry.endpoint == game.endpoint)
            {
                *entry = game;
            }
        } else if self.observed.len() < MAX_RESULTS {
            let mut observation = Observation {
                endpoint: game.endpoint,
                sample,
                received: now,
                times: VecDeque::with_capacity(3),
            };
            game.latency_ms = Some(observation.record(sample, *sent, now));
            self.observed.push(observation);
            games.push(game);
        }
    }

    fn expire(&mut self, now: Instant, games: &mut Vec<LocalGame>) {
        self.observed
            .retain(|offer| now.saturating_duration_since(offer.received) < REMOVE_AGE);
        games.retain_mut(|game| {
            let Some(offer) = self
                .observed
                .iter()
                .find(|offer| offer.endpoint == game.endpoint)
            else {
                return false;
            };
            if now.saturating_duration_since(offer.received) >= STALE_AGE {
                game.availability = Availability::Stale;
                game.here = None;
                game.latency_ms = None;
                game.invitation = None;
            }
            true
        });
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

fn ignored_unicast_error(error: &io::Error) -> bool {
    // A probe to a neighbour without a Places host can produce an asynchronous
    // UDP port-unreachable error on the shared discovery socket.
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset
    )
}
