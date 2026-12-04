use super::{TransportReceiver, bytes, decode};

#[test]
fn incomplete_gpu_water_tile_leaves_all_receivers_unchanged() -> Result<(), String> {
    let original = TransportReceiver {
        position: [0.0, -1.0, 0.0],
        ray_origin: [0.0, 1.0, 0.0],
        normal: [0.0, 1.0, 0.0],
        albedo: [0.5; 3],
        area: 1.0,
        surface: 0,
        attenuation: [1.0; 3],
    };
    let mut receivers = [original; 2];
    let wet = [0.25_f32, 0.5, 0.75, 1.0];
    let receipt = [2_u32, 1, 0, 0].map(f32::from_bits);
    let data_bytes = bytes::<[f32; 4]>(receivers.len());
    let missing_marker = [wet, [1.0, 1.0, 1.0, 0.0], receipt];
    assert!(
        decode(
            bytemuck::cast_slice(&missing_marker),
            data_bytes,
            &mut receivers
        )
        .is_err()
    );
    assert_eq!(receivers, [original; 2]);

    let complete = [wet, [1.0; 4], receipt];
    assert_eq!(
        decode(bytemuck::cast_slice(&complete), data_bytes, &mut receivers)?,
        1
    );
    assert_eq!(
        receivers,
        [
            TransportReceiver {
                attenuation: [0.25, 0.5, 0.75],
                ..original
            },
            original
        ],
    );
    Ok(())
}
