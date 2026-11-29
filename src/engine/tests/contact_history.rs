//! Independent caps, stable order and the post-cap maximum. Dense admission
//! is cheapest and deterministic at the recorder seam, without a solver fixture.
use super::{ContactHistory, ContactImpulse, FrameContacts};

#[test]
fn dense_history_keeps_independent_caps_and_updates_admitted_maxima() {
    let cap = 256_u64;
    let mut full = FrameContacts::default();
    let mut impulses = FrameContacts::default();
    let mut record = |a, b, impulse| {
        full.record(ContactHistory::PairsAndImpulses, impulse, || {
            (Some(a), Some(b))
        });
        impulses.record(ContactHistory::Impulses, impulse, || (Some(a), Some(b)));
    };
    for key in (1..=cap).rev() {
        record(key, 0, 0.0);
    }
    for key in (1..=cap).rev() {
        record(cap + 1, key, 1.0);
    }
    record(cap + 1, 0, 20.0);
    record(1, cap + 1, 3.0);
    record(cap + 1, 1, 2.0);
    record(1, cap + 1, f32::INFINITY);
    record(1, cap + 1, f32::NAN);
    record(1, cap + 1, -1.0);

    assert_eq!(
        full.pairs(),
        (1..=cap).map(|key| [0, key]).collect::<Vec<_>>(),
        "zero-impulse contacts fill the geometry cap in independently sorted order"
    );
    assert!(
        impulses.pairs().is_empty(),
        "bowling must not collect speculative pair history"
    );
    let expected: Vec<_> = (1..=cap)
        .map(|key| ContactImpulse {
            pair: [key, cap + 1],
            impulse: if key == 1 { 3.0 } else { 1.0 },
        })
        .collect();
    assert_eq!(
        full.impulses(),
        expected,
        "finite positive impulses have a separate first-admitted cap and still raise maxima"
    );
    assert_eq!(
        impulses.impulses(),
        expected,
        "dropping geometry history cannot change which impulses bowling sees"
    );
}
