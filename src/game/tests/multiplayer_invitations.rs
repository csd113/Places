use super::{INVITATION_TTL, Observation, STALE_AGE, Ticket, Tickets};
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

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
