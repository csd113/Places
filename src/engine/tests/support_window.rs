use super::{
    ArchitectureBox, RampSurface, StairSurface, WalkableFloor, WalkableRamp, WalkableRoom,
    WalkableStair,
};
use glam::Vec2;

#[test]
fn stepped_window_matches_stacked_edges_overlays_and_moving_decks() {
    let room = WalkableRoom {
        x0: 0.,
        x1: 3.,
        z0: 0.,
        z1: 2.,
        floor_y: 0.,
        regions: Vec::new(),
        stairs: vec![WalkableStair {
            surface: StairSurface {
                x: 0.,
                z: 0.,
                width: 3.,
                depth: 2.,
                offset_y: 0.,
                rise: 1.,
                steps: 4,
            },
            floor_y: 0.,
        }],
        ramps: vec![WalkableRamp {
            surface: RampSurface {
                x: 14.,
                z: 0.,
                width: -4.,
                depth: 1.,
                offset_y: 0.,
                rise: 2.,
            },
            floor_y: 0.,
            overlay: true,
            belt: None,
        }],
    };
    let above = WalkableRoom {
        floor_y: 3.,
        stairs: Vec::new(),
        ramps: Vec::new(),
        ..room.clone()
    };
    let mut floor = WalkableFloor {
        rooms: vec![room, above],
        ..WalkableFloor::default()
    };
    for top in [0.25, 0.9] {
        floor.deck_tops = vec![ArchitectureBox {
            min: [1., 0., 0.],
            max: [2., top, 2.],
        }];
        let mut local = floor.support_window(Vec2::new(-2., 0.));
        for x in [-0.009, 0., 0.75, 1., 1.5, 2., 3.009, 11., 14., 15., 1.] {
            for max in [0.4, 1.5, 3.1] {
                assert_eq!(
                    local(x, 0., max).map(f32::to_bits),
                    floor.height_below(x, 0., max).map(f32::to_bits),
                    "x={x}, max={max}, deck={top}"
                );
            }
        }
    }
}
