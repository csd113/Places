use super::Reservations;

#[test]
fn incremental_headroom_neither_refuses_a_sibling_nor_survives_pressure() {
    let mut charges = Reservations::default();
    let limit = 1024 * 1024;
    assert_eq!(charges.charge(256, true, limit, || 0), Ok(()));
    assert_eq!(charges.charge(128, true, limit, || 0), Ok(()));
    // A sibling needs all but one byte of the remaining headroom.
    assert_eq!(charges.charge(limit - 385, false, limit, || 0), Ok(()));
    assert_eq!(charges.charge(1, true, limit, || 0), Ok(()));
    assert_eq!(charges.charge(1, true, limit, || 0), Err(0));
    let mut tight = Reservations::default();
    assert_eq!(tight.charge(16, true, limit, || limit - 32), Ok(()));
    assert_eq!(tight.charge(1, true, limit, || limit - 16), Err(limit - 16));
    assert_eq!(tight.charge(u64::MAX, true, limit, || 0), Err(0));
}
