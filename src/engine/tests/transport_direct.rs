use super::{
    COMPLETED_ROW, FootprintGeometry, GpuLight, HardwareBackend, Zeroable, bytes, direct_batch,
    unpack_rows,
};

#[test]
fn full_metal_stencils_preserve_the_sample_budget_in_bounded_commands() {
    assert_eq!(direct_batch(HardwareBackend::Metal) * 64, 4_096);
    assert_eq!(direct_batch(HardwareBackend::Vulkan), 4_096);
}

#[test]
fn refined_readback_needs_a_completion_bit_even_for_black_light() -> Result<(), String> {
    const ROWS: usize = direct_batch(HardwareBackend::Metal);
    let rows: [Vec<_>; ROWS] = std::array::from_fn(|_| {
        (0..64_usize)
            .map(|_| FootprintGeometry {
                position: [0.0; 3],
                ray_origin: [0.0; 3],
                normal: [0.0, 1.0, 0.0],
            })
            .collect()
    });
    let light_bytes = bytes::<GpuLight>(rows.len());
    let lights = [GpuLight::zeroed(); ROWS];
    let mut mapped = bytemuck::cast_slice::<_, [u32; 4]>(&lights).to_vec();
    let third = mapped.len() + 2;
    mapped.extend([[0, 0, 0, COMPLETED_ROW | 64]; ROWS]);
    mapped.get_mut(third).ok_or("missing test metric")?[3] = 64;
    let mut missing = None;
    let result = unpack_rows(bytemuck::cast_slice(&mapped), light_bytes, &rows, |row| {
        missing = Some(512_000 + row);
    });
    assert_eq!(missing, Some(512_002));
    assert!(result.is_err_and(|error| error.contains("local row 2: completed=63 expected=64")));

    mapped.get_mut(third).ok_or("missing test metric")?[3] |= COMPLETED_ROW;
    let complete = unpack_rows(bytemuck::cast_slice(&mapped), light_bytes, &rows, |_| {})?;
    assert_eq!(complete.len(), rows.len());
    assert!(complete.iter().all(|sample| sample.water_taps == 64));
    Ok(())
}
