use super::PlayerName;
use super::protocol::{
    LocalGame, PACKET_BYTES, decode_offer, decode_probe, encode_offer, encode_probe,
};
use std::net::{Ipv4Addr, SocketAddrV4};

// A fixed-size datagram fixture protects version matching, request correlation
// and the untrusted boundaries without sockets, rendering, or a map bake.
#[test]
fn discovery_rejects_incompatible_and_malformed_datagrams() -> Result<(), String> {
    let token = 42_u64;
    let ip = Ipv4Addr::new(192, 168, 1, 10);
    let host = PlayerName::parse("Host").ok_or("fixture name is invalid")?;
    let game = LocalGame::new(SocketAddrV4::new(ip, 39210), &host, "The map");
    let mut probe = encode_probe(token);
    assert_eq!(decode_probe(&probe), Some(token));
    let version = probe.get_mut(10).ok_or("probe version missing")?;
    *version = 0;
    assert_eq!(decode_probe(&probe), None);

    let mut offer = encode_offer(token, &game);
    assert_eq!(decode_offer(&offer, token, ip), Some(game));
    assert_eq!(decode_offer(&offer, 43, ip), None);
    offer.push(0);
    assert_eq!(decode_offer(&offer, token, ip), None);
    offer.truncate(PACKET_BYTES);
    let name = offer.get_mut(22).ok_or("offer name missing")?;
    *name = b'\n';
    assert_eq!(decode_offer(&offer, token, ip), None);
    Ok(())
}
