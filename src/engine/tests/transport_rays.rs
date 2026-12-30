use super::{TransportScene, TransportTriangle};

#[test]
fn transmissive_sheet_preserves_underlying_hit_and_ray_budget() -> Result<(), String> {
    let face = |y| {
        TransportTriangle::new([0.0, y, 0.0], [0.0, y, 1.0], [1.0, y, 0.0], [0.5; 3])
            .ok_or("valid triangle")
    };
    let solid = face(0.0)?;
    let budget = TransportScene::new(vec![solid])
        .ok_or("solid")?
        .trace_mesh(1024)?
        .bytes();
    let sheet = face(1.0)?.with_transmissive(true);
    let scene = TransportScene::new(vec![sheet, solid]).ok_or("layered surfaces")?;
    let start = [0.25, 2.0, 0.25];
    assert!(!scene.occluded(start, [0.25, 0.5, 0.25]));
    let (_, id) = scene
        .intersect(start, [0.0, -1.0, 0.0])
        .ok_or("solid below sheet")?;
    assert_eq!(id, 1);
    assert_eq!(scene.hit_triangle(id), Some(&solid));
    // The fully transmissive surface must not consume a GPU ray record.
    let _mesh = scene.trace_mesh(budget)?;
    Ok(())
}
