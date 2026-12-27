//! GPU visibility and reflection passes can span both halves of the empty mask.
use super::{MAX_QUERIES, QUERY_BYTES, TimestampDecodeError, decode_milliseconds, pair_mask};

#[test]
fn late_empty_passes_do_not_hide_work_or_invalid_timestamps() {
    let mut ticks = vec![u64::MAX; usize::try_from(MAX_QUERIES).unwrap_or_default()];
    let mask = pair_mask(MAX_QUERIES);
    assert_eq!(u64::from(MAX_QUERIES).saturating_mul(8), QUERY_BYTES);
    let mut empty = mask;
    for (slot, pair) in ticks.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let stamp = match slot {
            0 => [5, 8],
            36 => [7, 9],
            62 => [17, 18],
            _ => continue,
        };
        pair.copy_from_slice(&stamp);
        empty &= !(1_u64 << slot);
    }
    let decode =
        |bits| decode_milliseconds(bytemuck::cast_slice(&ticks), MAX_QUERIES, 1_000_000.0, bits);
    assert!(matches!(decode(empty), Ok(ms) if ms.to_bits()==5.0_f32.to_bits()));
    assert!(matches!(
        decode(mask),
        Err(TimestampDecodeError::NoRenderedPasses)
    ));
    assert!(matches!(
        decode(empty & !(1_u64 << 63_u32)),
        Err(TimestampDecodeError::MissingBoundary {
            pair: 63,
            beginning: u64::MAX,
            end: u64::MAX
        })
    ));
}
