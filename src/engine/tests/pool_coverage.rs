use super::{DrawableSize, Mat4, PoolFootprint, Surface, Vec3};
use crate::engine::render::common::occlusion::clip_polygon;

#[test]
fn diagonal_pool_keeps_ripple_taps_across_strips() -> Result<(), &'static str> {
    let size = DrawableSize::new(1013, 509);
    let points = [[-0.8, 0.8, 0.5], [0.8, -0.8, 0.5], [-0.82, 0.8, 0.5]];
    let surface = Surface::from_triangle(points);
    let polygon = clip_polygon(&points.map(Vec3::from_array), &[]).ok_or("valid triangle")?;
    let mut pool = PoolFootprint::default();
    pool.include(Mat4::IDENTITY, size, surface.bounds, Some(&polygon));

    // The diagonal runs through UV (0.4845, 0.4845) and (0.4665, 0.4665).
    // Opposite maximum ripple shifts (+/-0.012 on both axes) move these
    // bilinear taps across the row boundary at y=242 in either direction.
    for (x, y) in [(503, 240), (459, 244)] {
        assert!(
            pool.strips()
                .ok_or("narrow diagonal footprint")?
                .any(|([left, top], span)| {
                    (left..left.saturating_add(span.width)).contains(&x)
                        && (top..top.saturating_add(span.height)).contains(&y)
                })
        );
    }

    // One indeterminate polygon disables the mask for the shared capture.
    pool.include(Mat4::IDENTITY, size, surface.bounds, None);
    assert!(pool.strips().is_none());
    assert!(pool.bounds().is_some());
    Ok(())
}
