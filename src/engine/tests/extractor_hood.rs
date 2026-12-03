use super::{Duct, Mat4, Quat, Vec3};

#[test]
fn chimney_reaches_two_ceilings_without_changing_width_or_overlap() {
    let hood = Mat4::from_rotation_translation(
        Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
        Vec3::new(2.0, 1.5, 3.0),
    );
    let short = Duct { height: 0.9 }.bounds(hood);
    let tall = Duct { height: 1.7 }.bounds(hood);
    let [short_min_x, short_base, short_min_z] = short.min;
    let [short_max_x, short_top, short_max_z] = short.max;
    let [tall_min_x, tall_base, tall_min_z] = tall.min;
    let [tall_max_x, tall_top, tall_max_z] = tall.max;
    let near = |point: f32, target: f32| (point - target).abs() < 0.000_01;
    assert!(
        near(short_top, 2.4),
        "short chimney reaches the first ceiling"
    );
    assert!(
        near(tall_top, 3.2),
        "long chimney reaches the second ceiling"
    );
    assert!(
        near(short_base, 1.895) && near(tall_base, short_base),
        "both chimney heights retain the same overlap inside the fixed sleeve"
    );
    assert!(
        near(short_min_x, tall_min_x)
            && near(short_max_x, tall_max_x)
            && near(short_min_z, tall_min_z)
            && near(short_max_z, tall_max_z),
        "chimney height leaves the rotated duct footprint unchanged"
    );
}
