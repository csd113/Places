use super::{INVITATION_TTL, Ticket, Tickets};
use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::time::Instant;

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
