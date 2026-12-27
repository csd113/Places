//! A partial upload must keep global offsets, including actors it leaves in place.
use super::{PreparedGeometry, Topology, append_transformed};
use glam::{Mat4, Vec3};

#[test]
fn separated_pose_changes_match_the_same_ranges_of_a_complete_upload() -> Result<(), String> {
    let points = [Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::ONE];
    let topology = Topology::new(&points, std::iter::once(Ok(&[[0, 1, 2], [1, 3, 2]][..])))?;
    let mut partial = PreparedGeometry::default();
    let mut full = PreparedGeometry::default();
    for (index, dirty) in (0_u8..).zip([true, false, true, true]) {
        let transform = Mat4::from_translation(Vec3::new(f32::from(index), 0.0, 0.0));
        let root = append_transformed(&topology, 1.0, transform, &mut partial, dirty)?;
        let expected = append_transformed(&topology, 1.0, transform, &mut full, true)?;
        assert_eq!(root.to_bits(), expected.to_bits());
    }
    assert_eq!(partial.node_count, full.node_count);
    assert_eq!(partial.triangle_count, full.triangle_count);
    let [complete] = full.writes.as_slice() else {
        return Err("Missing full upload".into());
    };
    let [first, last] = partial.writes.as_slice() else {
        return Err("Missing disjoint ranges".into());
    };
    assert_eq!(first.triangles.len(), 2);
    assert_eq!(last.triangle_base, 4);
    assert_eq!(last.node_base, 2);
    let nodes = complete
        .nodes
        .get(last.node_base..)
        .ok_or("missing nodes")?;
    let faces = complete
        .triangles
        .get(last.triangle_base..)
        .ok_or("missing faces")?;
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(nodes),
        bytemuck::cast_slice::<_, u8>(&last.nodes)
    );
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(faces),
        bytemuck::cast_slice::<_, u8>(&last.triangles)
    );
    Ok(())
}
