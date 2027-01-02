//! Fixed-size, versioned discovery datagrams. A reply cannot amplify its probe.

use super::{PlayerName, display_character};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::num::NonZeroU16;

pub(super) const PACKET_BYTES: usize = 192;
const MAP_BYTES: usize = 93;
pub(super) const COMPUTER_BYTES: usize = 24;
const PROBE: &[u8] = b"PLACES-LAN\x09Q";
const OFFER: &[u8] = b"PLACES-LAN\x09A";
pub(super) type Invitation = [u8; 16];

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(in crate::game) enum Availability {
    Open,
    FourSeatOne,
    FourSeatTwo,
    FourSeatThree,
    FourSeatFull,
    Joining,
    Full,
    Unavailable,
    Stale,
}

impl Availability {
    pub(super) const fn accepts_guest(self) -> bool {
        matches!(
            self,
            Self::Open | Self::FourSeatOne | Self::FourSeatTwo | Self::FourSeatThree
        )
    }

    pub(in crate::game) const fn label(self) -> &'static str {
        match self {
            Self::Open => "1/2 Open",
            Self::FourSeatOne => "1/4 Open",
            Self::FourSeatTwo => "2/4 Open",
            Self::FourSeatThree => "3/4 Open",
            Self::FourSeatFull => "4/4 Full",
            Self::Joining => "1/2 Joining",
            Self::Full => "2/2 Full",
            Self::Unavailable => "1/2 Unavailable",
            Self::Stale => "No response",
        }
    }

    const fn code(self) -> u8 {
        match self {
            Self::Open => 1,
            Self::Joining => 2,
            Self::Full => 3,
            Self::Unavailable => 4,
            Self::Stale => 5,
            Self::FourSeatOne => 6,
            Self::FourSeatTwo => 7,
            Self::FourSeatThree => 8,
            Self::FourSeatFull => 9,
        }
    }

    const fn decode(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Open),
            2 => Some(Self::Joining),
            3 => Some(Self::Full),
            4 => Some(Self::Unavailable),
            6 => Some(Self::FourSeatOne),
            7 => Some(Self::FourSeatTwo),
            8 => Some(Self::FourSeatThree),
            9 => Some(Self::FourSeatFull),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(in crate::game) struct LocalGame {
    pub(in crate::game) endpoint: SocketAddrV4,
    pub(in crate::game) host: PlayerName,
    pub(in crate::game) computer: String,
    pub(in crate::game) map: String,
    pub(in crate::game) availability: Availability,
    pub(in crate::game) here: Option<u8>,
    pub(in crate::game) latency_ms: Option<u16>,
    pub(super) invitation: Option<Invitation>,
}

impl LocalGame {
    pub(super) fn new(endpoint: SocketAddrV4, host: &PlayerName, map: &str) -> Self {
        Self {
            endpoint,
            host: host.clone(),
            computer: String::new(),
            map: map_display_name(map),
            availability: Availability::Open,
            here: None,
            latency_ms: None,
            invitation: None,
        }
    }

    pub(super) fn update(&mut self, host: &PlayerName, map: &str) {
        self.host.clone_from(host);
        self.map = map_display_name(map);
    }

    pub(in crate::game) const fn joinable(&self) -> bool {
        self.availability.accepts_guest() && self.invitation.is_some()
    }
}

pub(in crate::game) fn map_display_name(map: &str) -> String {
    let display: String = map
        .trim()
        .chars()
        .map(|ch| if display_character(ch) { ch } else { '?' })
        .collect();
    if display.is_empty() {
        "Untitled map".into()
    } else if display.len() <= MAP_BYTES {
        display
    } else {
        let start: String = display.chars().take(56).collect();
        let end = display
            .get(display.len().saturating_sub(34)..)
            .unwrap_or_default();
        format!("{start}...{end}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Probe {
    pub(super) search: u64,
    pub(super) sample: u64,
}

impl Probe {
    fn header(self, kind: &[u8]) -> Vec<u8> {
        let mut packet = Vec::with_capacity(PACKET_BYTES);
        packet.extend_from_slice(kind);
        packet.extend(self.search.to_be_bytes());
        packet.extend(self.sample.to_be_bytes());
        packet
    }
}

pub(super) fn encode_probe(probe: Probe) -> Vec<u8> {
    let mut packet = probe.header(PROBE);
    packet.resize(PACKET_BYTES, 0);
    packet
}

pub(super) fn decode_probe(packet: &[u8]) -> Option<Probe> {
    let (probe, padding) = read_header(packet, PROBE)?;
    padding.iter().all(|byte| *byte == 0).then_some(probe)
}

pub(super) fn encode_offer(probe: Probe, game: &LocalGame, ticket: Option<Invitation>) -> Vec<u8> {
    let mut packet = probe.header(OFFER);
    packet.extend(game.endpoint.port().to_be_bytes());
    packet.extend([game.availability.code(), game.here.unwrap_or_default()]);
    packet.extend(ticket.unwrap_or_default());
    for field in [game.host.as_str(), &game.computer, &game.map] {
        packet.extend_from_slice(field.as_bytes());
        packet.push(0);
    }
    packet.resize(PACKET_BYTES, 0);
    packet
}

pub(super) fn decode_offer(
    packet: &[u8],
    expected: u64,
    source: Ipv4Addr,
) -> Option<(u64, LocalGame)> {
    let (probe, offer_bytes) = read_header(packet, OFFER)?;
    if probe.search != expected {
        return None;
    }
    let (port_bytes, state_and_ticket) = offer_bytes.split_first_chunk()?;
    let port = NonZeroU16::new(u16::from_be_bytes(*port_bytes))?;
    let ([state, map_count], secured_fields) = state_and_ticket.split_first_chunk()?;
    let (ticket, names) = secured_fields.split_first_chunk()?;
    let availability = Availability::decode(*state)?;
    let here = *map_count;
    let invitation = (*ticket != [0; 16]).then_some(*ticket);
    if invitation.is_some() != availability.accepts_guest()
        || (here != 0 && (availability != Availability::Full || here != 1))
    {
        return None;
    }
    let (host, computer_and_map) = take_text(names)?;
    let (computer, map_and_padding) = take_text(computer_and_map)?;
    let (map, padding) = take_text(map_and_padding)?;
    if map.trim_matches(' ').is_empty()
        || map.len() > MAP_BYTES
        || computer.len() > COMPUTER_BYTES
        || !map.chars().chain(computer.chars()).all(display_character)
        || padding.iter().any(|byte| *byte != 0)
    {
        return None;
    }
    Some((
        probe.sample,
        LocalGame {
            endpoint: SocketAddrV4::new(source, port.get()),
            host: PlayerName::parse(host)?,
            computer: computer.to_owned(),
            map: map.to_owned(),
            availability,
            here: (here != 0).then_some(here),
            latency_ms: None,
            invitation,
        },
    ))
}

fn take_text(payload: &[u8]) -> Option<(&str, &[u8])> {
    let length = payload.iter().position(|byte| *byte == 0)?;
    let (field, delimiter) = payload.split_at_checked(length)?;
    let (_, remaining) = delimiter.split_first()?;
    Some((std::str::from_utf8(field).ok()?, remaining))
}

fn read_header<'a>(packet: &'a [u8], kind: &[u8]) -> Option<(Probe, &'a [u8])> {
    if packet.len() != PACKET_BYTES {
        return None;
    }
    let (search, remaining) = packet.strip_prefix(kind)?.split_first_chunk()?;
    let (sample, payload) = remaining.split_first_chunk()?;
    Some((
        Probe {
            search: u64::from_be_bytes(*search),
            sample: u64::from_be_bytes(*sample),
        },
        payload,
    ))
}
