use super::{INVITATION_TTL, Nearby, Observation, STALE_AGE, Ticket, Tickets};
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

// A deterministic boundary fixture protects the one-pass fallback from
// probing a guessed subnet, its own host, or an unbounded address range.
#[test]
fn nearby_discovery_only_probes_usable_peers_on_a_small_lan() -> Result<(), String> {
    let own = Ipv4Addr::new(192, 168, 1, 129);
    let mask = Ipv4Addr::new(255, 255, 255, 252);
    let peer = Ipv4Addr::new(192, 168, 1, 130);
    let outside = Ipv4Addr::new(192, 168, 1, 126);
    let mut nearby = Nearby::new(own, mask).ok_or("A private /30 LAN should be eligible")?;
    assert_eq!(
        nearby.addresses().collect::<Vec<_>>(),
        vec![peer],
        "Only the other usable address belongs to this subnet"
    );
    assert!(
        nearby.addresses().next().is_none(),
        "Nearby discovery must never sweep the same addresses twice"
    );
    assert!(
        nearby.contains_peer(peer) && !nearby.contains_peer(own) && !nearby.contains_peer(outside),
        "Only verified peers on the selected subnet can be refreshed by unicast"
    );
    for disallowed_mask in [
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::new(255, 255, 254, 0),
        Ipv4Addr::new(255, 255, 255, 250),
        Ipv4Addr::new(255, 255, 255, 254),
    ] {
        assert!(
            Nearby::new(own, disallowed_mask).is_none(),
            "Invalid, large, or point-to-point ranges cannot be probed: {disallowed_mask}"
        );
    }
    assert!(
        Nearby::new(Ipv4Addr::new(203, 0, 113, 129), mask).is_none(),
        "Public addresses must never be probed"
    );
    Ok(())
}

// Port-unreachable from a previously probed neighbor must not skip the next
// address, and a persistently failing peer must not keep the pass alive.
#[test]
fn nearby_discovery_retries_an_interrupted_destination_within_its_budget() -> Result<(), String> {
    let own = Ipv4Addr::new(10, 0, 0, 1);
    let mask = Ipv4Addr::new(255, 255, 255, 252);
    let peer = Ipv4Addr::new(10, 0, 0, 2);
    let mut nearby = Nearby::new(own, mask).ok_or("A private /30 LAN should be eligible")?;
    let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
    for expected in 1..=3 {
        let (address, attempt) = nearby.next_attempt().ok_or("Retry skipped a live peer")?;
        assert_eq!(
            (address, attempt),
            (peer, expected),
            "Retry must target the same peer"
        );
        nearby.retry_send(address, attempt, &reset);
    }
    assert!(!nearby.has_work(), "Attempts must stop at the retry limit");
    Ok(())
}

// One in-memory invitation exercises source binding, retransmission reuse,
// replay rejection and expiry without a network, sleep or map package.
#[test]
fn invitation_is_source_bound_single_use_and_expires() -> Result<(), String> {
    let issued = Instant::now();
    let source = Ipv4Addr::new(192, 168, 1, 20);
    let wrong_source = Ipv4Addr::new(192, 168, 1, 21);
    let invitation = [19; 16];
    let token = 44;
    let mut tickets = Tickets(VecDeque::from([Ticket {
        source,
        token,
        invitation,
        issued,
    }]));
    assert_eq!(
        tickets
            .issue(source, token, issued)
            .map_err(|error| error.to_string())?,
        invitation
    );
    assert!(
        !tickets.claim(wrong_source, invitation, issued),
        "different source claimed invitation"
    );
    assert!(
        tickets.claim(source, invitation, issued),
        "invited source rejected"
    );
    assert!(
        !tickets.claim(source, invitation, issued),
        "invitation reused after claim"
    );
    tickets.0.push_back(Ticket {
        source,
        token,
        invitation,
        issued,
    });
    let expired = issued
        .checked_add(INVITATION_TTL)
        .ok_or("fixture time overflow")?;
    assert!(
        !tickets.claim(source, invitation, expired),
        "expired invitation accepted"
    );
    Ok(())
}

// A previous spike must stop affecting the displayed measurement when it ages
// out, even if a new reply kept the game row from going stale.
#[test]
fn discovery_latency_uses_recent_monotonic_round_trips() -> Result<(), String> {
    let started = Instant::now();
    let at = |offset: Duration| started.checked_add(offset).ok_or("fixture clock overflow");
    let mut observation = Observation {
        endpoint: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 1234),
        sample: 0,
        received: started,
        times: VecDeque::new(),
    };
    assert_eq!(
        observation.record(0, started, at(Duration::from_millis(430))?),
        430
    );
    let fresh_probe = at(STALE_AGE)?;
    let reply = at(STALE_AGE.saturating_add(Duration::from_millis(470)))?;
    assert_eq!(observation.record(1, fresh_probe, reply), 470);
    let next_seen = at(STALE_AGE.saturating_add(Duration::from_millis(500)))?;
    assert_eq!(observation.record(2, reply, next_seen), 470);
    let after_expiry = at(STALE_AGE
        .saturating_mul(2)
        .saturating_add(Duration::from_millis(480)))?;
    let fresh_reply = after_expiry
        .checked_add(Duration::from_millis(20))
        .ok_or("fixture clock overflow")?;
    assert_eq!(observation.record(3, after_expiry, fresh_reply), 20);
    Ok(())
}
