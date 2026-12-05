//! Deterministic LAN wave checks with synthetic times and no network or assets.

use super::{Actor, Clock, FRESH_FOR, Mailbox, PeerWave, Visits, Wave};
use std::time::{Duration, Instant};

#[test]
fn wave_requires_a_recent_echo_and_both_current_visits() -> Result<(), String> {
    let now = Instant::now();
    let later = now.checked_add(FRESH_FOR).ok_or("invalid test clock")?;
    let visits = Visits { local: 2, peer: 3 };
    let actor = Actor {
        visit: visits.peer,
        reset: 4,
    };
    let mut clock = Clock::new([1; 16]);
    let echo = clock.issue_pose(5, now);
    let wave = Wave {
        sender_visit: visits.peer,
        recipient_visit: visits.local,
        echo,
    };

    assert!(
        clock
            .received(Visits { peer: 4, ..visits }, wave, 1, actor, now)
            .is_none(),
        "the sender's old visit cannot animate a new arrival"
    );
    assert!(
        clock
            .received(Visits { local: 3, ..visits }, wave, 1, actor, now)
            .is_none(),
        "the receiver's old visit cannot animate a new arrival"
    );
    let accepted = clock
        .received(visits, wave, 1, actor, now)
        .ok_or("fresh wave rejected")?;
    assert_eq!(accepted.local_reset, 5, "the echoed pose owns the reset");
    assert!(
        clock.received(visits, wave, 1, actor, now).is_none(),
        "duplicate cue delivery cannot restart a wave"
    );
    assert!(
        clock.received(visits, wave, 2, actor, later).is_none(),
        "a delayed transport frame expires against the local clock"
    );

    let recent_old_echo = clock.issue_pose(5, later);
    clock.clear_visit();
    let new_visits = Visits { local: 3, peer: 4 };
    let new_actor = Actor {
        visit: new_visits.peer,
        ..actor
    };
    let stale_echo = Wave {
        sender_visit: new_visits.peer,
        recipient_visit: new_visits.local,
        echo: recent_old_echo,
    };
    assert!(
        clock
            .received(new_visits, stale_echo, 2, new_actor, later)
            .is_none(),
        "even a fresh old echo is cleared on travel"
    );
    let new_wave = Wave {
        echo: clock.issue_pose(0, later),
        ..stale_echo
    };
    assert!(
        clock
            .received(new_visits, new_wave, 2, new_actor, later)
            .is_some(),
        "a new wave after travel still works"
    );

    let mut reconnect = Clock::new([2; 16]);
    let fresh_echo = reconnect.issue_pose(5, now);
    assert!(
        reconnect.received(visits, wave, 1, actor, now).is_none(),
        "a different session cannot reuse a previous connection's echo"
    );
    assert!(
        reconnect
            .received(
                visits,
                Wave {
                    echo: fresh_echo,
                    ..wave
                },
                1,
                actor,
                now
            )
            .is_some(),
        "the new session accepts its own traffic immediately"
    );
    Ok(())
}

#[test]
fn wave_mailbox_drops_expired_and_replaced_player_cues() -> Result<(), String> {
    let now = Instant::now();
    let expires = now.checked_add(FRESH_FOR).ok_or("invalid test clock")?;
    let mailbox = Mailbox::default();
    let wave = || PeerWave {
        actor: Actor { visit: 1, reset: 2 },
        local_reset: 3,
        expires,
    };
    mailbox.set_member(Some("room"), false);
    mailbox.set_receiving(true);
    mailbox.request("room", 3, now);
    assert!(
        !mailbox.take_request(3, expires),
        "an expired local press cannot be transmitted"
    );
    mailbox.request("room", 3, now);
    mailbox.request("room", 3, now);
    assert!(
        !mailbox.take_request(2, now),
        "a press after reset must await the new player pose"
    );
    assert!(mailbox.take_request(3, now), "accept the first press");
    assert!(mailbox.take_request(3, now), "accept the next press");
    assert!(
        !mailbox.take_request(3, now),
        "consume each press only once"
    );

    mailbox.receive(wave());
    assert!(
        mailbox.take_received("room", 4, now).is_none(),
        "a queued cue cannot survive a same-map receiver reset"
    );
    mailbox.receive(wave());
    assert!(
        mailbox.take_received("room", 3, expires).is_none(),
        "delayed main-thread consumption cannot restart an expired cue"
    );

    mailbox.request("room", 3, now);
    mailbox.receive(wave());
    mailbox.depart();
    mailbox.receive(wave());
    mailbox.set_member(Some("room"), false);
    assert!(
        !mailbox.take_request(3, now) && mailbox.take_received("room", 3, now).is_none(),
        "travel clears queues and closes admission immediately"
    );
    mailbox.set_member(Some("room"), true);
    mailbox.receive(wave());
    let next_expiry = expires
        .checked_add(Duration::from_millis(1))
        .ok_or("invalid second cue clock")?;
    let next = PeerWave {
        expires: next_expiry,
        ..wave()
    };
    mailbox.receive(next);
    assert_eq!(
        mailbox.take_received("room", 3, now).map(|cue| cue.expires),
        Some(expires),
        "the first cue survives a second packet before the frame"
    );
    assert_eq!(
        mailbox.take_received("room", 3, now).map(|cue| cue.expires),
        Some(next_expiry),
        "the next frame consumes the next cue in order"
    );
    assert!(
        mailbox.take_received("room", 3, now).is_none(),
        "each cue is consumed once"
    );
    mailbox.receive(wave());
    mailbox.set_receiving(false);
    mailbox.receive(wave());
    mailbox.set_member(Some("room"), true);
    mailbox.receive(wave());
    mailbox.set_receiving(true);
    assert!(
        mailbox.take_received("room", 3, now).is_none(),
        "cues queued before or during unavailable presentation cannot resume"
    );
    mailbox.receive(wave());
    assert!(
        mailbox.take_received("room", 3, now).is_some(),
        "new cues are admitted again after gameplay resumes"
    );
    Ok(())
}
