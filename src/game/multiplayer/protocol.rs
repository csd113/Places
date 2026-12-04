//! Fixed-size, versioned discovery datagrams. The reply cannot amplify a probe.

use super::{PlayerName, display_character};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::num::NonZeroU16;

pub(super) const PACKET_BYTES: usize = 192;
const MAP_BYTES: usize = 128;
// Keep both message kinds on the same protocol version. The token correlates
// responses to an open search socket and carries no authentication claims.
const PROBE: &[u8] = b"PLACES-LAN\x02Q";
const OFFER: &[u8] = b"PLACES-LAN\x02A";
pub(super) type Invitation = [u8; 16];

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(in crate::game) struct LocalGame {
    pub(in crate::game) endpoint: SocketAddrV4,
    pub(in crate::game) host: PlayerName,
    pub(in crate::game) map: String,
    pub(super) invitation: Invitation,
}

impl LocalGame {
    pub(super) fn new(endpoint: SocketAddrV4, host: &PlayerName, map: &str) -> Self {
        Self {
            endpoint,
            host: host.clone(),
            map: map_display_name(map),
            invitation: [0; 16],
        }
    }

    pub(super) fn update(&mut self, host: &PlayerName, map: &str) {
        self.host.clone_from(host);
        self.map = map_display_name(map);
    }
}

pub(super) fn map_display_name(map: &str) -> String {
    let display: String = map
        .trim()
        .chars()
        .take(MAP_BYTES)
        .map(|ch| if display_character(ch) { ch } else { '?' })
        .collect();
    if display.is_empty() {
        "Untitled map".into()
    } else {
        display
    }
}

pub(super) fn encode_probe(token: u64) -> Vec<u8> {
    let mut packet = Vec::with_capacity(PACKET_BYTES);
    packet.extend_from_slice(PROBE);
    packet.extend(token.to_be_bytes());
    packet.resize(PACKET_BYTES, 0);
    packet
}

pub(super) fn decode_probe(packet: &[u8]) -> Option<u64> {
    let (token, padding) = read_header(packet, PROBE)?;
    padding.iter().all(|byte| *byte == 0).then_some(token)
}

pub(super) fn encode_offer(token: u64, game: &LocalGame, invitation: Invitation) -> Vec<u8> {
    let mut packet = Vec::with_capacity(PACKET_BYTES);
    packet.extend_from_slice(OFFER);
    packet.extend(token.to_be_bytes());
    packet.extend(game.endpoint.port().to_be_bytes());
    packet.extend(invitation);
    packet.extend_from_slice(game.host.as_str().as_bytes());
    packet.push(0);
    packet.extend_from_slice(game.map.as_bytes());
    packet.resize(PACKET_BYTES, 0);
    packet
}

pub(super) fn decode_offer(packet: &[u8], expected: u64, source: Ipv4Addr) -> Option<LocalGame> {
    let (token, offer_bytes) = read_header(packet, OFFER)?;
    if token != expected {
        return None;
    }
    let (port_bytes, remaining) = offer_bytes.split_first_chunk()?;
    let port = NonZeroU16::new(u16::from_be_bytes(*port_bytes))?;
    let (invitation, names) = remaining.split_first_chunk()?;
    let (host, map_and_padding) = take_text(names)?;
    let (map_bytes, padding) = take_text(map_and_padding)?;
    let map = std::str::from_utf8(map_bytes).ok()?;
    if map.trim_matches(' ').is_empty()
        || map.len() > MAP_BYTES
        || !map.chars().all(display_character)
        || padding.iter().any(|byte| *byte != 0)
    {
        return None;
    }
    Some(LocalGame {
        endpoint: SocketAddrV4::new(source, port.get()),
        host: PlayerName::parse(std::str::from_utf8(host).ok()?)?,
        map: map.to_owned(),
        invitation: *invitation,
    })
}

fn take_text(payload: &[u8]) -> Option<(&[u8], &[u8])> {
    let length = payload.iter().position(|byte| *byte == 0)?;
    let (text, delimiter) = payload.split_at_checked(length)?;
    let (_, remaining) = delimiter.split_first()?;
    Some((text, remaining))
}

fn read_header<'a>(packet: &'a [u8], kind: &[u8]) -> Option<(u64, &'a [u8])> {
    if packet.len() != PACKET_BYTES {
        return None;
    }
    let (token, payload) = packet.strip_prefix(kind)?.split_first_chunk()?;
    Some((u64::from_be_bytes(*token), payload))
}
