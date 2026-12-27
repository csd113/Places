use crate::engine::{
    level::{DecalDef, DecalSurface},
    render::{decal_quad_points, decal_quad_points_rotated},
};
use glam::Vec3;

#[test]
fn raw_decal_corners_keep_the_authored_frame_and_winding() -> Result<(), String> {
    let mut decal: DecalDef = serde_json::from_str(
        r#"{"x":-1.5,"y":2,"z":3,"width":2,"height":0.5,"surface":"ceiling","material":"sheet"}"#,
    )
    .map_err(|e| e.to_string())?;
    let centre = Vec3::new(-1.5, 2.0, 3.0);
    for (surface, right, up) in [
        (DecalSurface::Floor, Vec3::X, Vec3::NEG_Z),
        (DecalSurface::Ceiling, Vec3::X, Vec3::Z),
        (DecalSurface::WallNorth, Vec3::NEG_X, Vec3::Y),
        (DecalSurface::WallSouth, Vec3::X, Vec3::Y),
        (DecalSurface::WallWest, Vec3::Z, Vec3::Y),
        (DecalSurface::WallEast, Vec3::NEG_Z, Vec3::Y),
    ] {
        decal.surface = surface;
        let raw = decal_quad_points(&decal).ok_or("raw corners")?;
        let rotated = decal_quad_points_rotated(&decal, 90.0).ok_or("rotated corners")?;
        for ((u, v), (point, turned)) in [
            (-1.0_f32, -0.25_f32),
            (1.0, -0.25),
            (1.0, 0.25),
            (-1.0, 0.25),
        ]
        .into_iter()
        .zip(raw.into_iter().zip(rotated))
        {
            let expected = right.mul_add(Vec3::splat(u), up.mul_add(Vec3::splat(v), centre));
            let quarter = up.mul_add(Vec3::splat(u), right.mul_add(Vec3::splat(-v), centre));
            assert_eq!(Vec3::from(point), expected);
            assert!(Vec3::from(turned).abs_diff_eq(quarter, 1.0e-6));
        }
    }
    assert!(decal_quad_points_rotated(&decal, f32::NAN).is_none());
    decal.width = 0.0;
    assert!(decal_quad_points(&decal).is_none());
    Ok(())
}
