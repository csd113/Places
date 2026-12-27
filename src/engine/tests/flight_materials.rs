use super::{FloorSurfaces, SurfaceMaterials};
use crate::engine::{
    assets::AssetCatalog,
    level::{GroundSurfaces, LevelDef},
    materials::{GroundSurface, MaterialTable},
};
use glam::Vec3;

#[test]
fn top_finish_controls_traction_contacts_and_impact_independently_of_side_and_patch()
-> Result<(), String> {
    let catalog = AssetCatalog::from_json_str(
        r#"{"format_version":2,"assets":[
        {"id":"ice","display_name":"Ice","asset_class":"core","asset_type":"material","source":"definition","texture":"tex","ground_surface":"ice","ground_friction":0.13},
        {"id":"tile","display_name":"Tile","asset_class":"core","asset_type":"material","source":"definition","texture":"tex","ground_friction":0.91},
        {"id":"tex","display_name":"Sheet","asset_class":"core","asset_type":"texture","source":"file","model":"unused.webp"}
    ]}"#,
    )?;
    let mut level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"flights","name":"Flights",
        "spawn":{"x":0.5,"z":0.5},"defaults":{"floor":"ice","floor_shine":0.6},
        "rooms":[{"width":6,"depth":6,"height":4,"material":"wood"}],
        "ramps":[{"x":1,"z":1,"width":4,"depth":1,"rise":0.8,"edge_material":"rail","shine":0.2}],
        "stairs":[{"x":1,"z":3,"width":4,"depth":1,"rise":0.8,"steps":4,"riser_material":"riser","side_material":"side","shine":0.2}],
        "floor_patches":[{"x":1,"z":1,"width":4,"depth":3,"material":"carpet"}]
    }"#).map_err(|e| e.to_string())?;
    for (paint, id, surface, friction) in [
        (None, "ice", GroundSurface::Ice, 0.13_f32),
        (Some("tile"), "tile", GroundSurface::Normal, 0.91),
    ] {
        let ramp = level.ramps.first_mut().ok_or("ramp")?;
        let stair = level.stairs.first_mut().ok_or("stairs")?;
        ramp.material = paint.map(String::from);
        stair.material = paint.map(String::from);
        let expected = crate::engine::level::MaterialRef::with_shine(
            id,
            Some(if paint.is_some() { 0.2 } else { 0.6 }),
        );
        assert_eq!(ramp.top_ref(&level.defaults), expected);
        assert_eq!(stair.top_ref(&level.defaults), expected);
        assert_eq!(ramp.edge_ref().map(|r| r.id), Some("rail"));
        assert_eq!(stair.riser_ref().map(|r| r.id), Some("riser"));
        assert_eq!(stair.side_ref().map(|r| r.id), Some("side"));
        let table = MaterialTable::logical(&level, &catalog, None);
        let traction = GroundSurfaces::from_level(&level, &table);
        let contact = FloorSurfaces::from_level(&level, &table);
        let impact = SurfaceMaterials::from_level(&level);
        for (z, pitch, tread) in [(1.5_f32, 0.3_f32, 0.3_f32), (3.5, 0.5, 0.4)] {
            assert_eq!(traction.at(2.5, z, pitch), surface);
            assert_eq!(impact.at(Vec3::new(2.5, tread, z)), Some(id));
            assert_eq!(impact.at(Vec3::new(2.5, pitch, z)), Some(id));
            let corners = [
                (2.4, z - 0.1),
                (2.6, z - 0.1),
                (2.6, z + 0.1),
                (2.4, z + 0.1),
            ]
            .map(|(x, depth)| Vec3::new(x, tread, depth));
            let material = contact.material(corners, 0.0);
            assert!((material.base_friction - friction).abs() < 1.0e-6);
            assert!(material.patches.is_empty());
        }
        assert_eq!(impact.at(Vec3::new(2.5, 0.0, 2.5)), Some("carpet"));
        assert_eq!(impact.at(Vec3::new(0.5, 0.0, 0.5)), Some("wood"));
    }
    Ok(())
}
