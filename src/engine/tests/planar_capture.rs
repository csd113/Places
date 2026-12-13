//! Planar routing, mirrored half-space ownership and camera uniform reset.
use super::CaptureFrame;
use crate::engine::render::{
    common::reflections::ReflectionPlane,
    wgpu::world::{CameraUniform, camera_uniform_changed},
};
use crate::engine::spatial::Aabb;
use glam::{Mat4, Vec3, Vec4};

#[test]
fn pool_keeps_probe_fallback_and_yields_to_visible_mirrors() {
    use crate::engine::lighting::reflections::{
        ReflectionSurface, nearest_visible_plane, route_surfaces,
    };
    use crate::engine::materials::{MaterialReflection, ReflectionMode};
    use crate::engine::render::wgpu::material::reflection_mode_for;

    let surface = |material, pool, x| ReflectionSurface {
        material,
        pool,
        bounds: Aabb {
            min: [x, 0.0, 0.0],
            max: [x + 1.0, 0.0, 1.0],
        },
        normal: Some([0.0, 1.0, 0.0]),
        positions: [[x, 0.0, 0.0], [x, 0.0, 1.0], [x + 1.0, 0.0, 0.0]].into_iter(),
    };
    let materials =
        [ReflectionMode::Probe, ReflectionMode::Planar].map(|mode| MaterialReflection {
            mode,
            strength: 0.3,
        });
    let routing = route_surfaces(
        [
            surface(0, true, 0.0),
            surface(0, false, 2.0),
            surface(1, false, 5.0),
        ]
        .into_iter(),
        &materials,
        materials.len(),
    );
    assert_eq!(routing.probe_points.len(), 1);
    let pool = routing.plane_of_range(0);
    assert!(pool.is_some());
    assert_eq!(routing.plane_of_range(1), None);
    let eye = [0.5, 1.6, 0.5];
    let near = |bounds: &Aabb| bounds.min[0] < 1.0;
    assert_eq!(nearest_visible_plane(&routing, eye, true, near), pool);
    assert_eq!(nearest_visible_plane(&routing, eye, false, near), None);
    assert_eq!(
        nearest_visible_plane(&routing, [0.5, -0.1, 0.5], true, near),
        None
    );
    let mirror = nearest_visible_plane(&routing, eye, true, |_| true);
    assert_eq!(mirror, routing.plane_of_range(2));
    assert_eq!(reflection_mode_for(1, pool, pool, true, true, false), 2);
    assert_eq!(reflection_mode_for(1, pool, mirror, true, true, false), 1);
    assert_eq!(reflection_mode_for(1, pool, None, true, true, false), 1);
    assert_eq!(reflection_mode_for(1, pool, pool, true, true, true), 0);
}

#[test]
fn planar_capture_retains_real_camera_side_and_preserves_projection() {
    for (normal, offset, eye) in [
        ([0.0, 1.0, 0.0], 0.0, Vec3::new(6.4, 1.8, 3.4)),
        ([0.0, 1.0, 0.0], -2.0, Vec3::new(0.0, 1.0, 3.0)),
        ([1.0, 0.0, 0.0], -3.0, Vec3::new(5.0, 1.0, 2.0)),
    ] {
        let plane = ReflectionPlane {
            pool: false,
            normal,
            offset,
            bounds: Aabb::EMPTY,
        };
        let main = CaptureFrame::new(Mat4::IDENTITY, eye).world_frame();
        let capture = CaptureFrame::planar(&main, &plane);
        let clip = Vec4::from_array(capture.clip_plane);
        assert!(
            clip.dot(eye.extend(1.0)) > 0.0,
            "real side must remain drawable"
        );
        assert!(
            clip.dot(capture.eye.extend(1.0)) < 0.0,
            "backing on mirrored-eye side must be discarded"
        );
        assert_eq!(
            capture.view_projection,
            super::planar_view_projection(main.view_projection, &plane),
            "clipping must not change depth, far plane, XY projection or transparency distances"
        );
        assert_eq!(main.eye, eye, "direct-view state must remain unchanged");
    }
}

#[test]
fn camera_upload_tracks_clip_changes_and_resets_for_probe_and_direct_views() {
    let main = CameraUniform::new(Mat4::IDENTITY, Vec3::ZERO);
    let planar = main.with_clip_plane([0.0, 1.0, 0.0, 0.0]);
    assert!(
        camera_uniform_changed(Some(main), planar),
        "same matrix/eye with changed clip plane must upload"
    );
    assert!(
        !camera_uniform_changed(Some(planar), planar),
        "still capture must reuse its uniform"
    );
    assert!(
        camera_uniform_changed(Some(planar), main),
        "probe/direct reuse must clear planar clipping"
    );
    assert_eq!(
        CaptureFrame::new(Mat4::IDENTITY, Vec3::ZERO).clip_plane,
        [0.0; 4],
        "probe captures must not clip against a stale plane"
    );
}
