use super::PlayerName;
use super::play::{CHAT_BYTES, ChatText, Colours, RegroupGrant, Visit};
use super::protocol::{
    Availability, LocalGame, PACKET_BYTES, Probe, decode_offer, decode_probe, encode_offer,
    encode_probe,
};
use super::transport::{PlayMessage, is_frame_length_valid};
use crate::game::player_colour::PlayerColour;
use std::net::{Ipv4Addr, SocketAddrV4};

// A fixed-size datagram fixture protects version matching, request correlation
// and the untrusted boundaries without sockets, rendering, or a map bake.
#[test]
fn discovery_rejects_incompatible_and_malformed_datagrams() -> Result<(), String> {
    let probe_id = Probe {
        search: 42,
        sample: 3,
    };
    let ip = Ipv4Addr::new(192, 168, 1, 10);
    let host = PlayerName::parse("Host").ok_or("fixture name is invalid")?;
    let mut game = LocalGame::new(SocketAddrV4::new(ip, 39210), &host, "The map");
    let mut probe = encode_probe(probe_id);
    assert_eq!(decode_probe(&probe), Some(probe_id));
    let version = probe.get_mut(10).ok_or("probe version missing")?;
    *version = 0;
    assert_eq!(decode_probe(&probe), None);

    game.computer = "A friendly device".into();
    let ticket = Some([7; 16]);
    game.invitation = ticket;
    let mut offer = encode_offer(probe_id, &game, ticket);
    assert_eq!(offer.len(), PACKET_BYTES);
    assert_eq!(
        decode_offer(&offer, probe_id.search, ip),
        Some((probe_id.sample, game.clone()))
    );
    assert_eq!(decode_offer(&offer, 43, ip), None);
    offer.push(0);
    assert_eq!(decode_offer(&offer, probe_id.search, ip), None);
    offer.truncate(PACKET_BYTES);
    let name = offer.get_mut(48).ok_or("offer name missing")?;
    *name = b'\n';
    assert_eq!(decode_offer(&offer, probe_id.search, ip), None);

    // A full host stays visible without accidentally issuing a joinable offer.
    game.availability = Availability::Full;
    game.here = Some(1);
    let invalid_offer = encode_offer(probe_id, &game, ticket);
    assert_eq!(decode_offer(&invalid_offer, probe_id.search, ip), None);
    game.invitation = None;
    let full_offer = encode_offer(probe_id, &game, None);
    assert_eq!(
        decode_offer(&full_offer, probe_id.search, ip),
        Some((probe_id.sample, game))
    );
    Ok(())
}

// A saved Tab assignment must keep its gameplay action and provide a usable
// roster fallback, including when the first alternate is already occupied.
#[test]
fn roster_key_preserves_existing_tab_and_fallback_bindings() {
    use crate::game::settings::KeyBindings;
    let preferred = KeyBindings::default();
    assert_eq!(super::roster_key(&preferred).1, "Tab");
    let rebound = KeyBindings {
        forward: "TAB".into(),
        interact: "F2".into(),
        ..preferred
    };
    assert_eq!(super::roster_key(&rebound).1, "F3");
}

// Reject an oversized length before allocating or reading a network frame.
// Covers both wire frame kinds using only their untrusted size fields.
#[test]
fn session_frame_sizes_are_bounded_before_reading() {
    assert!(is_frame_length_valid(1, 4096), "control boundary rejected");
    assert!(
        !is_frame_length_valid(1, 4097),
        "oversized control accepted"
    );
    assert!(is_frame_length_valid(2, 65536), "data boundary rejected");
    assert!(!is_frame_length_valid(2, 65537), "oversized data accepted");
    assert!(
        is_frame_length_valid(3, 98304),
        "Horde scene boundary rejected"
    );
    assert!(
        !is_frame_length_valid(3, 98305),
        "oversized Horde scene accepted"
    );
    assert!(
        !is_frame_length_valid(2, 0),
        "empty data could stall the transfer"
    );
    assert!(!is_frame_length_valid(0, 1), "unknown frame kind accepted");
}

// A maximum-sized message must keep the complete sender while its body
// fits the same four-line budget used for each of the five composer entries.
#[test]
fn chat_wrap_preserves_the_sender_and_all_message_bytes() {
    let sender = "Visitor With A Long Name";
    let message = format!("{sender}: {}", "long word ".repeat(12));
    let lines = super::presence::wrap_chat(&message, sender.len().saturating_add(1));
    assert!(lines.first().is_some_and(|line| line.starts_with(sender)));
    assert_eq!(lines.len(), 4);
    assert!(lines.iter().all(|line| line.len() <= 38));
    assert_eq!(lines.concat(), message);
}

// Beyond the frame length, bytes from an active peer must stay within the
// game's glyph set and the mannequin's finite world-space presentation budget.
#[test]
fn active_peer_chat_and_pose_respect_gameplay_bounds() -> Result<(), String> {
    let chat = "x".repeat(CHAT_BYTES);
    assert!(ChatText::parse(&chat).is_some());
    assert!(ChatText::parse(&format!("{chat}!")).is_none());
    assert!(ChatText::parse("one\ntwo").is_none());
    assert!(ChatText::parse("   ").is_none());

    let decode = |height: f32| -> Result<bool, String> {
        let packet = serde_json::json!({"kind":"pose", "stamp":1_u64, "reset":0_u64, "pose": {
            "feet":[0.0_f32, height, 2.0_f32], "yaw":0.5_f32, "speed":2.0_f32, "stance":"walking"
        }});
        let event = serde_json::from_value(packet).map_err(|error| error.to_string())?;
        let PlayMessage::Pose {
            pose,
            stamp: _,
            reset: _,
            wave: _,
        } = event
        else {
            return Err("test pose did not decode".into());
        };
        Ok(pose.valid())
    };
    assert!(decode(0.0)?);
    assert!(!decode(100_001.0)?);
    Ok(())
}

// Matching preferences are ordinary on two clean installs. Negotiation must
// produce distinct ephemeral tints while accepting a visible saved contrast.
#[test]
fn host_assigns_distinct_effective_colours() -> Result<(), String> {
    let saved = PlayerColour::default();
    let twins = Colours::choose(saved, saved);
    assert_eq!(twins.host, saved);
    assert_ne!(twins.guest, saved);
    let pale = PlayerColour::parse("#D1CCBC").ok_or("fixture tint is invalid")?;
    let pair = Colours::choose(saved, pale);
    assert_eq!(pair.host, saved);
    assert_eq!(pair.guest, pale);
    Ok(())
}

// A second click can arrive on either side of the reply. Neither may replace
// the grant before the frame loop consumes it, and a decline releases it.
#[test]
fn repeated_regroup_keeps_the_first_grant_until_use_or_decline() {
    let mut grant = RegroupGrant::default();
    assert!(grant.request());
    assert!(!grant.request());
    grant = RegroupGrant::Approved("annex".into());
    assert!(!grant.request());
    assert!(!grant.use_for("lobby"));
    assert!(grant.use_for("annex"));
    assert!(!grant.use_for("annex"));
    assert!(grant.request());
    grant = RegroupGrant::Approved("lobby".into());
    assert!(grant.decline());
    assert!(!grant.decline());
    assert!(grant.request());
}

// Independent travel can reach the target before a host's regroup reply.
// Declining that reply must still release the host's grant so a retry works.
#[test]
fn arrival_crossing_a_regroup_reply_can_still_release_the_host_grant() -> Result<(), String> {
    let mut guest_grant = RegroupGrant::default();
    assert!(guest_grant.request());
    let mut host_grant = RegroupGrant::Approved("annex".into());
    let arrived_guest = Visit::new("annex".into());
    let target = Some("annex");
    guest_grant.receive_reply(target, target)?;
    assert_eq!(arrived_guest.settled(), target);
    assert!(
        guest_grant.decline(),
        "the already-present guest must send its decline"
    );
    assert!(
        host_grant.decline(),
        "the host must accept another request after the decline"
    );
    assert!(guest_grant.request());
    Ok(())
}
