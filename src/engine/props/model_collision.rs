use glam::{Mat4, Quat, Vec3};

use crate::engine::collision::WallAabb;
use crate::engine::level::PropDef;
use crate::engine::spatial::{Aabb, transform_bounds};

#[derive(Clone, Copy)]
pub struct StockBox {
    pub center: Vec3,
    pub half: Vec3,
    axis: Option<Vec3>,
}

impl StockBox {
    const fn new(center: [f32; 3], half: [f32; 3]) -> Self {
        Self {
            center: Vec3::from_array(center),
            half: Vec3::from_array(half),
            axis: None,
        }
    }

    const fn bounds([x0, y0, z0]: [f32; 3], [x1, y1, z1]: [f32; 3]) -> Self {
        Self::new(
            [
                f32::midpoint(x0, x1),
                f32::midpoint(y0, y1),
                f32::midpoint(z0, z1),
            ],
            [(x1 - x0) * 0.5, (y1 - y0) * 0.5, (z1 - z0) * 0.5],
        )
    }

    const fn tilted(center: [f32; 3], half: [f32; 3], axis: [f32; 3]) -> Self {
        Self {
            axis: Some(Vec3::from_array(axis)),
            ..Self::new(center, half)
        }
    }

    pub fn rotation(self) -> Quat {
        self.axis.map_or(Quat::IDENTITY, |axis| {
            Quat::from_rotation_arc(Vec3::Y, axis.normalize())
        })
    }

    pub fn player_box(self, placement: &Mat4) -> WallAabb {
        let [dx, dy, dz] = self.half.to_array();
        let bounds = if self.axis.is_some() {
            let transform = placement.mul_mat4(&Mat4::from_rotation_translation(
                self.rotation(),
                self.center,
            ));
            transform_bounds(
                &Aabb {
                    min: [-dx, -dy, -dz],
                    max: [dx, dy, dz],
                },
                &transform,
            )
        } else {
            // Keep the existing bounds calculation bit-exact for compiled stock.
            let [x, y, z] = self.center.to_array();
            transform_bounds(
                &Aabb {
                    min: [x - dx, y - dy, z - dz],
                    max: [x + dx, y + dy, z + dz],
                },
                placement,
            )
        };
        let [min_x, min_y, min_z] = bounds.min;
        let [max_x, max_y, max_z] = bounds.max;
        WallAabb {
            min_x,
            max_x,
            min_y,
            max_y,
            min_z,
            max_z,
            step_up: 0.0,
            oriented: None,
        }
    }
}

const FOLDING_TABLE: &[StockBox] = &[
    StockBox::new([0.0, 0.720, 0.0], [0.900, 0.025, 0.375]),
    StockBox::new([-0.695, 0.325, -0.253], [0.029, 0.325, 0.029]),
    StockBox::new([-0.695, 0.325, 0.253], [0.029, 0.325, 0.029]),
    StockBox::new([0.695, 0.325, -0.253], [0.029, 0.325, 0.029]),
    StockBox::new([0.695, 0.325, 0.253], [0.029, 0.325, 0.029]),
    StockBox::new([-0.695, 0.521, 0.0], [0.018, 0.018, 0.244]),
    StockBox::new([0.695, 0.521, 0.0], [0.018, 0.018, 0.244]),
    StockBox::new([-0.695, 0.671, 0.0], [0.029, 0.025, 0.280]),
    StockBox::new([0.695, 0.671, 0.0], [0.029, 0.025, 0.280]),
    StockBox::new([0.0, 0.673, -0.225], [0.705, 0.023, 0.025]),
];

const TABLE: &[StockBox] = &[
    StockBox::bounds([-0.7, 0.706, -0.4], [0.7, 0.75, 0.4]),
    StockBox::new([-0.620, 0.353, -0.330], [0.034, 0.353, 0.034]),
    StockBox::new([-0.620, 0.353, 0.330], [0.034, 0.353, 0.034]),
    StockBox::new([0.620, 0.353, -0.330], [0.034, 0.353, 0.034]),
    StockBox::new([0.620, 0.353, 0.330], [0.034, 0.353, 0.034]),
    StockBox::bounds([-0.60, 0.603, -0.330], [0.60, 0.673, -0.300]),
    StockBox::bounds([-0.60, 0.603, 0.300], [0.60, 0.673, 0.330]),
    StockBox::bounds([-0.620, 0.603, -0.31], [-0.590, 0.673, 0.31]),
    StockBox::bounds([0.590, 0.603, -0.31], [0.620, 0.673, 0.31]),
    StockBox::bounds([-0.650, 0.670, -0.350], [0.650, 0.706, -0.305]),
    StockBox::bounds([-0.650, 0.670, 0.305], [0.650, 0.706, 0.350]),
    StockBox::bounds([-0.648, 0.670, -0.308], [-0.602, 0.706, 0.308]),
    StockBox::bounds([0.602, 0.670, -0.308], [0.648, 0.706, 0.308]),
];

const SIDEWAYS_TABLE: &[StockBox] = &[
    StockBox::bounds([-0.375, 0.0, -0.4], [-0.331, 1.4, 0.4]),
    StockBox::new([0.022, 0.080, -0.330], [0.353, 0.034, 0.034]),
    StockBox::new([0.022, 0.080, 0.330], [0.353, 0.034, 0.034]),
    StockBox::new([0.022, 1.320, -0.330], [0.353, 0.034, 0.034]),
    StockBox::new([0.022, 1.320, 0.330], [0.353, 0.034, 0.034]),
    StockBox::bounds([-0.298, 0.100, -0.330], [-0.228, 1.300, -0.300]),
    StockBox::bounds([-0.298, 0.100, 0.300], [-0.228, 1.300, 0.330]),
    StockBox::bounds([-0.298, 0.080, -0.31], [-0.228, 0.110, 0.31]),
    StockBox::bounds([-0.298, 1.290, -0.31], [-0.228, 1.320, 0.31]),
    StockBox::bounds([-0.331, 0.050, -0.350], [-0.295, 1.350, -0.305]),
    StockBox::bounds([-0.331, 0.050, 0.305], [-0.295, 1.350, 0.350]),
    StockBox::bounds([-0.331, 0.052, -0.308], [-0.295, 0.098, 0.308]),
    StockBox::bounds([-0.331, 1.302, -0.308], [-0.295, 1.348, 0.308]),
];

const PARTY_TABLE: &[StockBox] = &[
    StockBox::bounds([-1.05, 0.702, -0.425], [1.05, 0.75, 0.425]),
    StockBox::new([-0.720, 0.015, -0.300], [0.025, 0.015, 0.025]),
    StockBox::new([-0.720, 0.015, 0.300], [0.025, 0.015, 0.025]),
    StockBox::new([0.720, 0.015, -0.300], [0.025, 0.015, 0.025]),
    StockBox::new([0.720, 0.015, 0.300], [0.025, 0.015, 0.025]),
    StockBox::tilted(
        [-0.677, 0.359, -0.275],
        [0.021, 0.348, 0.021],
        [0.086, 0.687, 0.051],
    ),
    StockBox::tilted(
        [-0.677, 0.359, 0.275],
        [0.021, 0.348, 0.021],
        [0.086, 0.687, -0.051],
    ),
    StockBox::tilted(
        [0.677, 0.359, -0.275],
        [0.021, 0.348, 0.021],
        [-0.086, 0.687, 0.051],
    ),
    StockBox::tilted(
        [0.677, 0.359, 0.275],
        [0.021, 0.348, 0.021],
        [-0.086, 0.687, -0.051],
    ),
    StockBox::new([-0.720, 0.230, 0.0], [0.013, 0.013, 0.296]),
    StockBox::new([0.720, 0.230, 0.0], [0.013, 0.013, 0.296]),
    StockBox::tilted(
        [-0.506, 0.533, -0.249],
        [0.010, 0.245, 0.010],
        [0.364, 0.326, 0.0],
    ),
    StockBox::tilted(
        [-0.506, 0.533, 0.249],
        [0.010, 0.245, 0.010],
        [0.364, 0.326, 0.0],
    ),
    StockBox::tilted(
        [0.506, 0.533, -0.249],
        [0.010, 0.245, 0.010],
        [-0.364, 0.326, 0.0],
    ),
    StockBox::tilted(
        [0.506, 0.533, 0.249],
        [0.010, 0.245, 0.010],
        [-0.364, 0.326, 0.0],
    ),
    StockBox::new([0.0, 0.690, 0.0], [0.680, 0.022, 0.020]),
    StockBox::new([0.0, 0.691, -0.249], [0.700, 0.018, 0.017]),
    StockBox::new([0.0, 0.691, 0.249], [0.700, 0.018, 0.017]),
    StockBox::new([-0.634, 0.696, 0.0], [0.035, 0.019, 0.290]),
    StockBox::new([0.634, 0.696, 0.0], [0.035, 0.019, 0.290]),
];

const COFFEE_TABLE: &[StockBox] = &[
    StockBox::bounds([-0.70, 0.415, -0.40], [0.70, 0.46, 0.40]),
    StockBox::new([-0.596, 0.2075, -0.298], [0.031, 0.2075, 0.031]),
    StockBox::new([-0.596, 0.2075, 0.298], [0.031, 0.2075, 0.031]),
    StockBox::new([0.596, 0.2075, -0.298], [0.031, 0.2075, 0.031]),
    StockBox::new([0.596, 0.2075, 0.298], [0.031, 0.2075, 0.031]),
    StockBox::bounds([-0.6225, 0.105, -0.323], [0.6225, 0.131, 0.323]),
    StockBox::new([0.0, 0.128, -0.305], [0.585, 0.0095, 0.008]),
    StockBox::new([0.0, 0.128, 0.305], [0.585, 0.0095, 0.008]),
    StockBox::new([0.0, 0.366, -0.298], [0.585, 0.0435, 0.0145]),
    StockBox::new([0.0, 0.366, 0.298], [0.585, 0.0435, 0.0145]),
    StockBox::new([-0.596, 0.366, 0.0], [0.0145, 0.0435, 0.283]),
    StockBox::new([0.596, 0.366, 0.0], [0.0145, 0.0435, 0.283]),
];

const STORAGE_RACK: &[StockBox] = &[
    StockBox::bounds([-0.598, 0.1512, -0.270], [0.598, 0.1625, 0.270]),
    StockBox::bounds([-0.598, 0.6319, -0.270], [0.598, 0.6625, 0.270]),
    StockBox::bounds([-0.598, 1.1319, -0.270], [0.598, 1.1625, 0.270]),
    StockBox::bounds([-0.598, 1.6319, -0.270], [0.598, 1.6625, 0.270]),
    StockBox::new([-0.581, 0.83125, -0.236], [0.034, 0.83125, 0.0365]),
    StockBox::new([-0.581, 0.83125, 0.236], [0.034, 0.83125, 0.0365]),
    StockBox::new([0.581, 0.83125, -0.236], [0.034, 0.83125, 0.0365]),
    StockBox::new([0.581, 0.83125, 0.236], [0.034, 0.83125, 0.0365]),
    StockBox::new([-0.599, 1.774, -0.25725], [0.0165, 0.126, 0.01525]),
    StockBox::new([-0.599, 1.774, 0.25725], [0.0165, 0.126, 0.01525]),
    StockBox::new([0.599, 1.774, -0.25725], [0.0165, 0.126, 0.01525]),
    StockBox::new([0.599, 1.774, 0.25725], [0.0165, 0.126, 0.01525]),
];

const CLOTHING_RACK: &[StockBox] = &[
    StockBox::new([-0.527, 0.0365, 0.0], [0.0405, 0.0365, 0.311]),
    StockBox::new([0.527, 0.0365, 0.0], [0.0405, 0.0365, 0.311]),
    StockBox::new([-0.527, 0.766, 0.0], [0.021, 0.711, 0.020]),
    StockBox::new([0.527, 0.766, 0.0], [0.021, 0.711, 0.020]),
    StockBox::new([-0.527, 0.121, 0.0], [0.028, 0.060, 0.028]),
    StockBox::new([0.527, 0.121, 0.0], [0.028, 0.060, 0.028]),
    StockBox::new([0.0, 0.260, 0.0], [0.535, 0.016, 0.016]),
    StockBox::new([0.0, 1.467, 0.0], [0.692, 0.024, 0.023]),
    StockBox::new([-0.527, 1.458, 0.0], [0.029, 0.044, 0.029]),
    StockBox::new([0.527, 1.458, 0.0], [0.029, 0.044, 0.029]),
    StockBox::new([-0.694, 1.467, 0.0], [0.021, 0.031, 0.031]),
    StockBox::new([0.694, 1.467, 0.0], [0.021, 0.031, 0.031]),
];

const ROUND_PARTY_TABLE: &[StockBox] = &[
    StockBox::bounds([-0.144, 0.708, -0.600], [0.144, 0.750, -0.565]),
    StockBox::bounds([-0.282, 0.708, -0.565], [0.282, 0.750, -0.490]),
    StockBox::bounds([-0.413, 0.708, -0.490], [0.413, 0.750, -0.370]),
    StockBox::bounds([-0.521, 0.708, -0.370], [0.521, 0.750, -0.200]),
    StockBox::bounds([-0.590, 0.708, -0.200], [0.590, 0.750, 0.200]),
    StockBox::bounds([-0.521, 0.708, 0.200], [0.521, 0.750, 0.370]),
    StockBox::bounds([-0.413, 0.708, 0.370], [0.413, 0.750, 0.490]),
    StockBox::bounds([-0.282, 0.708, 0.490], [0.282, 0.750, 0.565]),
    StockBox::bounds([-0.144, 0.708, 0.565], [0.144, 0.750, 0.600]),
    StockBox::new([0.0, 0.385, 0.0], [0.047, 0.330, 0.049]),
    StockBox::new([0.0, 0.696, 0.0], [0.150, 0.020, 0.150]),
    StockBox::new([0.0, 0.062, 0.0], [0.065, 0.026, 0.068]),
    StockBox::tilted(
        [0.230, 0.0495, 0.0],
        [0.025, 0.231, 0.022],
        [-0.460, 0.031, 0.0],
    ),
    StockBox::tilted(
        [-0.230, 0.0495, 0.0],
        [0.025, 0.231, 0.022],
        [0.460, 0.031, 0.0],
    ),
    StockBox::tilted(
        [0.0, 0.0495, 0.230],
        [0.022, 0.231, 0.025],
        [0.0, 0.031, -0.460],
    ),
    StockBox::tilted(
        [0.0, 0.0495, -0.230],
        [0.022, 0.231, 0.025],
        [0.0, 0.031, 0.460],
    ),
    StockBox::new([0.460, 0.012, 0.0], [0.030, 0.012, 0.030]),
    StockBox::new([-0.460, 0.012, 0.0], [0.030, 0.012, 0.030]),
    StockBox::new([0.0, 0.012, 0.460], [0.030, 0.012, 0.030]),
    StockBox::new([0.0, 0.012, -0.460], [0.030, 0.012, 0.030]),
];

const BOOKSHELF: &[StockBox] = &[
    StockBox::bounds([-0.500, 0.0, -0.175], [-0.448, 1.800, 0.175]),
    StockBox::bounds([0.448, 0.0, -0.175], [0.500, 1.800, 0.175]),
    StockBox::bounds([-0.448, 1.750, -0.175], [0.448, 1.800, 0.175]),
    StockBox::bounds([-0.448, 0.030, -0.175], [0.448, 1.774, -0.151]),
    StockBox::bounds([-0.448, 0.010, -0.175], [0.448, 0.060, 0.175]),
    StockBox::bounds([-0.448, 0.435, -0.175], [0.448, 0.485, 0.175]),
    StockBox::bounds([-0.448, 0.862, -0.175], [0.448, 0.912, 0.175]),
    StockBox::bounds([-0.448, 1.289, -0.175], [0.448, 1.339, 0.175]),
    StockBox::bounds([-0.445, 0.001, 0.1035], [0.445, 0.051, 0.1385]),
    StockBox::bounds([-0.3775, 0.062, -0.0885], [-0.3125, 0.272, 0.1365]),
    StockBox::bounds([-0.2695, 0.062, -0.0885], [-0.1885, 0.304, 0.1365]),
    StockBox::bounds([-0.1455, 0.062, -0.0885], [-0.0805, 0.336, 0.1365]),
    StockBox::bounds([-0.0375, 0.062, -0.0885], [0.0435, 0.368, 0.1365]),
    StockBox::bounds([0.0865, 0.062, -0.0885], [0.1515, 0.272, 0.1365]),
    StockBox::bounds([-0.3635, 0.489, -0.0885], [-0.2985, 0.795, 0.1365]),
    StockBox::bounds([-0.2555, 0.489, -0.0885], [-0.1745, 0.699, 0.1365]),
    StockBox::bounds([-0.1315, 0.489, -0.0885], [-0.0665, 0.731, 0.1365]),
    StockBox::bounds([-0.0235, 0.489, -0.0885], [0.0575, 0.763, 0.1365]),
    StockBox::bounds([0.1005, 0.489, -0.0885], [0.1655, 0.795, 0.1365]),
    StockBox::bounds([-0.3775, 0.916, -0.0885], [-0.3125, 1.190, 0.1365]),
    StockBox::bounds([-0.2695, 0.916, -0.0885], [-0.1885, 1.222, 0.1365]),
    StockBox::bounds([-0.1455, 0.916, -0.0885], [-0.0805, 1.126, 0.1365]),
    StockBox::bounds([-0.0375, 0.916, -0.0885], [0.0435, 1.158, 0.1365]),
    StockBox::bounds([0.0865, 0.916, -0.0885], [0.1515, 1.190, 0.1365]),
    StockBox::bounds([-0.3635, 1.343, -0.0885], [-0.2985, 1.585, 0.1365]),
    StockBox::bounds([-0.2555, 1.343, -0.0885], [-0.1745, 1.617, 0.1365]),
    StockBox::bounds([-0.1315, 1.343, -0.0885], [-0.0665, 1.649, 0.1365]),
    StockBox::bounds([-0.0235, 1.343, -0.0885], [0.0575, 1.553, 0.1365]),
    StockBox::bounds([0.1005, 1.343, -0.0885], [0.1655, 1.585, 0.1365]),
    StockBox::bounds([0.230, 0.0665, -0.101], [0.420, 0.1035, 0.113]),
    StockBox::bounds([0.230, 0.1105, -0.101], [0.420, 0.1475, 0.113]),
];

const INSTITUTIONAL_CHAIR: &[StockBox] = &[
    StockBox::bounds([-0.215, 0.428, -0.215], [0.215, 0.464, 0.215]),
    StockBox::tilted(
        [0.0, 0.698, -0.187],
        [0.2125, 0.119, 0.012],
        [0.0, 0.231, -0.032],
    ),
    StockBox::tilted(
        [-0.2101, 0.2275, -0.202],
        [0.013, 0.213, 0.013],
        [0.0458, 0.419, 0.060],
    ),
    StockBox::tilted(
        [-0.2101, 0.2275, 0.202],
        [0.013, 0.213, 0.013],
        [0.0458, 0.419, -0.060],
    ),
    StockBox::tilted(
        [0.2101, 0.2275, -0.202],
        [0.013, 0.213, 0.013],
        [-0.0458, 0.419, 0.060],
    ),
    StockBox::tilted(
        [0.2101, 0.2275, 0.202],
        [0.013, 0.213, 0.013],
        [-0.0458, 0.419, -0.060],
    ),
    StockBox::tilted(
        [-0.1851, 0.6055, -0.1965],
        [0.011, 0.210, 0.011],
        [0.0, 0.417, -0.043],
    ),
    StockBox::tilted(
        [0.1851, 0.6055, -0.1965],
        [0.011, 0.210, 0.011],
        [0.0, 0.417, -0.043],
    ),
    StockBox::new([-0.202, 0.420, 0.0], [0.012, 0.012, 0.200]),
    StockBox::new([0.202, 0.420, 0.0], [0.012, 0.012, 0.200]),
    StockBox::new([0.0, 0.417, -0.175], [0.200, 0.010, 0.010]),
    StockBox::new([0.0, 0.417, 0.175], [0.200, 0.010, 0.010]),
    StockBox::new([-0.233, 0.014, -0.2323], [0.016, 0.014, 0.016]),
    StockBox::new([-0.233, 0.014, 0.2323], [0.016, 0.014, 0.016]),
    StockBox::new([0.233, 0.014, -0.2323], [0.016, 0.014, 0.016]),
    StockBox::new([0.233, 0.014, 0.2323], [0.016, 0.014, 0.016]),
    StockBox::bounds([-0.2185, 0.460, -0.135], [-0.1975, 0.478, -0.085]),
    StockBox::bounds([0.1975, 0.460, -0.135], [0.2185, 0.478, -0.085]),
];

const MALL_BENCH: &[StockBox] = &[
    StockBox::tilted(
        [0.0, 0.432, 0.039],
        [0.900, 0.181, 0.018],
        [0.0, 0.0184, 0.362],
    ),
    StockBox::bounds([-0.897, 0.420, 0.219], [0.897, 0.456, 0.240]),
    StockBox::tilted(
        [0.0, 0.451, -0.159],
        [0.900, 0.055, 0.026],
        [0.0, 0.054, -0.092],
    ),
    StockBox::tilted(
        [0.0, 0.637, -0.223],
        [0.900, 0.163, 0.025],
        [0.0, 0.313, -0.054],
    ),
    StockBox::bounds([-0.897, 0.784, -0.272], [0.897, 0.8045, -0.229]),
    StockBox::bounds([-0.6815, 0.0, -0.1305], [-0.5985, 0.432, 0.2225]),
    StockBox::bounds([0.5985, 0.0, -0.1305], [0.6815, 0.432, 0.2225]),
];

// Metres from the Blender floor origin. Keep the bench knee space, cart
// tray and underside of the service deck open for rigid items.
const WORKBENCH: &[StockBox] = &[
    StockBox::bounds([-1.0, 0.836, -0.425], [1.0, 0.90, 0.425]),
    StockBox::bounds([-0.868, 0.172, -0.323], [-0.328, 0.808, 0.366]),
    StockBox::bounds([-0.95, 0.0, -0.382], [-0.874, 0.836, -0.307]),
    StockBox::bounds([-0.95, 0.0, 0.307], [-0.874, 0.836, 0.382]),
    StockBox::bounds([0.874, 0.0, -0.382], [0.95, 0.836, -0.307]),
    StockBox::bounds([0.874, 0.0, 0.307], [0.95, 0.836, 0.382]),
    StockBox::bounds([-0.9, 0.48, -0.357], [0.9, 0.82, -0.307]),
];

const INSTRUMENT_CART: &[StockBox] = &[
    StockBox::bounds([-0.425, 0.797, -0.254], [0.335, 0.841, 0.236]),
    StockBox::bounds([-0.425, 0.166, -0.254], [0.335, 0.21, 0.236]),
    StockBox::bounds([-0.425, 0.83, -0.254], [0.335, 0.878, -0.24]),
    StockBox::bounds([-0.425, 0.83, 0.222], [0.335, 0.878, 0.236]),
    StockBox::bounds([-0.425, 0.83, -0.24], [-0.409, 0.879, 0.222]),
    StockBox::bounds([0.319, 0.83, -0.24], [0.335, 0.879, 0.222]),
    StockBox::bounds([-0.405, 0.0, -0.239], [-0.365, 0.797, -0.189]),
    StockBox::bounds([-0.405, 0.0, 0.171], [-0.365, 0.797, 0.221]),
    StockBox::bounds([0.275, 0.0, -0.239], [0.315, 0.797, -0.189]),
    StockBox::bounds([0.275, 0.0, 0.171], [0.315, 0.797, 0.221]),
    StockBox::bounds([0.383, 0.898, -0.233], [0.425, 0.94, 0.215]),
];

const CATWALK_STAIRS: &[StockBox] = &[
    StockBox::bounds([-0.75, 0.0, 0.3], [0.75, 0.18, 0.6]),
    StockBox::bounds([-0.75, 0.18, 0.0], [0.75, 0.36, 0.3]),
    StockBox::bounds([-0.75, 0.36, -0.3], [0.75, 0.54, 0.0]),
    StockBox::bounds([-0.75, 0.54, -0.6], [0.75, 0.72, -0.3]),
];

pub fn stock(prop: &PropDef) -> Option<&'static [StockBox]> {
    if !prop.solid || prop.span.is_some() || !prop.scale.is_finite() || prop.scale <= 0.0 {
        return None;
    }
    let (size, parts) = match prop.model.as_str() {
        "laboratory:workbench" => ([2.0, 0.90, 0.85], WORKBENCH),
        "laboratory:instrument_cart" => ([0.85, 0.94, 0.526], INSTRUMENT_CART),
        "laboratory:catwalk_stairs" => ([1.502, 0.72, 1.2], CATWALK_STAIRS),
        "backrooms:folding_table_institutional" => ([1.8, 0.745, 0.75], FOLDING_TABLE),
        "core:table" => ([1.4, 0.75, 0.8], TABLE),
        "core:table_sideways" => ([0.75, 1.4, 0.8], SIDEWAYS_TABLE),
        "arcade:party_table_rect" => ([2.1, 0.75, 0.85], PARTY_TABLE),
        "arcade:party_table_round" => ([1.2, 0.75287, 1.2], ROUND_PARTY_TABLE),
        "home:coffee_table" => ([1.4, 0.46, 0.8], COFFEE_TABLE),
        "home:bookshelf" => ([1.0, 1.8, 0.35], BOOKSHELF),
        "backrooms:stackable_chair_institutional" => {
            ([0.49792, 0.816_955, 0.4966], INSTITUTIONAL_CHAIR)
        }
        "janitor:metal_storage_rack" => ([1.230_001, 1.9, 0.545_001], STORAGE_RACK),
        "mall:clothing_rack" => ([1.43, 1.502, 0.622], CLOTHING_RACK),
        "mall:bench" => ([1.8, 0.8045, 0.5128], MALL_BENCH),
        _ => return None,
    };
    // Some Home placements use a bare fixed marker, not an authored shape.
    let uses_default_physics = prop.physics.as_ref().is_none_or(|profile| {
        matches!(prop.model.as_str(), "home:coffee_table" | "home:bookshelf")
            && *profile == crate::engine::physics::PhysicsDef::default()
    });
    (uses_default_physics
        && prop
            .size
            .is_none_or(|authored| authored.map(f32::to_bits) == size.map(f32::to_bits)))
    .then_some(parts)
}
