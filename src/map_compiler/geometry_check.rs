//! The map geometry checker: a read-only, deterministic validator for level
//! geometry.
//!
//! Run it from the game binary:
//!
//! ```text
//! places --check-geometry --level tests/fixtures/levels/level0_pit.json --json report.json
//! places --check-geometry --level tests/fixtures/levels/geometry_broken.json --markers-obj markers.obj
//! places --repair-geometry --level tests/fixtures/levels/repair/wall_step_x.json --plan plan.json
//! ```
//!
//! The repair planner is read-only: it shares the exact [`wall_joints`]
//! classification the checker reports and emits a machine-readable plan for
//! reviewing affected walls. Apply authored changes in the editor.
//!
//! It builds the level exactly the way the game does — the loader validation,
//! the level preparation pass (fixture/decal snapping and automatic trim), the
//! static geometry emitter and the collision derivation — and then reports
//! what is measurably wrong in that interpretation. Nothing here re-implements
//! an emitter: the checks read the produced [`LevelMesh`](crate::engine::render::LevelMesh), the engine's own
//! collision boxes and the level data.
//!
//! # Confirmed defects and heuristic warnings
//!
//! Every finding is either an **error** (a confirmed, measurable defect such as
//! a degenerate triangle, a duplicated coplanar surface, an overlapping
//! opening pair or an uncovered curved primitive) or a **warning** (a
//! heuristic such as a face pair with opposing normals, a room leaking into
//! the void, a perimeter run with no wall or opening, a collider with no
//! nearby mesh, a duplicated prop placement or a large prop layer sitting a
//! few millimetres off the walkable floor under it). Warnings
//! can be deliberate and are then suppressed by a narrow
//! [`crate::engine::level::GeometryIntentDef`] annotation in `geometry_intent`; errors
//! are never suppressed.
//!
//! # Honest limitations
//!
//! The checker proves nothing about levels it does not read, and it is not a
//! watertightness proof: open-plan edges, doorways, stair openings, pools,
//! carpet holes and every other intentionally open space are legitimate and
//! are only flagged when they read as a leak into the *void*. It sees the
//! asset-less mesh (prop placeholders, no GLB geometry) and does not validate
//! prop models, textures or the rendered image. It reports findings, not
//! fixes; the repair planner only *plans* them and never writes a source.
//!
//! Exit statuses: `0` no confirmed defects, `1` confirmed defects, `2` usage or
//! file/parse failure.

mod cli;
mod colliders;
pub mod construction;
mod findings;
mod joints;
mod openings;
mod perimeter;
mod repair;
mod routes;
mod seams;
mod surfaces;

pub use cli::{CliOptions, dispatch_cli, exit_usage, main, options_from_args, run};
use colliders::{SpatialHash, authored_colliders};
pub use findings::{
    CHECK_FORMAT, CHECK_VERSION, CheckReport, CheckTally, Finding, Marker, Severity,
};
pub use joints::{
    JOINT_ADJACENCY_M, JOINT_ANGULAR_TOL_DEG, JOINT_MAX_AUTO_SHIFT_M, JOINT_MIN_LENGTH_M,
    JOINT_MIN_Y_M, JOINT_NEAR_ADJACENCY_M, JOINT_PLANE_TOL_M, WallJoint, quantise, wall_joints,
};
pub(crate) use repair::preview_alignment;
pub use repair::{
    REPAIR_FORMAT, REPAIR_VERSION, RepairCliOptions, repair_main, repair_options_from_args,
    run_repair,
};
use surfaces::collect_triangles;

use std::sync::atomic::{AtomicBool, Ordering};

use std::collections::{BTreeMap, HashMap};

use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::render::SurfaceKey;

/// Caps on how many findings one check lists; the summary still counts every
/// finding, and one final entry names the truncation.
const MAX_FINDINGS_PER_CHECK: usize = 200;

/// Runs the checker for one already-parsed level.
#[must_use]
pub fn check_level(level: &LevelDef, source: &str, validated: bool) -> CheckReport {
    check_controlled(level, source, validated, None)
}

/// Same deterministic full analysis with cooperative cancellation. Callers must
/// discard a partial report when their token is set.
#[must_use]
pub fn check_level_cancellable(
    level: &LevelDef,
    source: &str,
    validated: bool,
    cancel: &AtomicBool,
) -> CheckReport {
    check_controlled(level, source, validated, Some(cancel))
}
fn check_controlled<'a>(
    level: &'a LevelDef,
    source: &str,
    validated: bool,
    cancel: Option<&'a AtomicBool>,
) -> CheckReport {
    let mut checker = Checker::new(level);
    checker.cancel = cancel;
    let surfaces = LevelSurfaces::new(level);

    let materials = crate::engine::render::logical_materials(level);
    let catalog = crate::engine::loader::PropCatalog::builtin();
    let mesh = crate::engine::render::build_level_geometry_with_catalog_and_materials(
        level, &catalog, &materials,
    );

    if !checker.cancelled() {
        checker.check_mesh(&mesh);
        seams::wall_uv(&mut checker, &mesh, &materials);
    }
    let triangles = collect_triangles(&mesh);
    if !checker.cancelled() {
        checker.check_duplicate_surfaces(&triangles);
    }
    if !checker.cancelled() {
        checker.check_wall_joints(&surfaces, &triangles, &materials);
    }

    let colliders = authored_colliders(level, &surfaces);
    let engine_boxes = level.collision_aabbs();
    let index = SpatialHash::build(&triangles);
    if !checker.cancelled() {
        checker.check_colliders(&colliders, &engine_boxes, &triangles, &index);
    }
    // The placeholder mesh uses the fallback catalog, but prop sizes are read
    // from the shipped catalog so the layering heuristic sees real extents.
    checker.check_props(
        &crate::engine::loader::PropCatalog::load_default(),
        &surfaces,
    );
    if !checker.cancelled() {
        checker.check_openings(&surfaces);
    }
    if !checker.cancelled() {
        for (slot, decal) in level.decals.iter().enumerate() {
            if checker.cancelled() {
                break;
            }
            if let Err(message) = surfaces.check_decal_receiver(slot, decal) {
                let height = if decal.surface.is_ceiling() {
                    surfaces.ceiling_y_at(decal.x, decal.z)
                } else {
                    surfaces.floor_y_at(decal.x, decal.z).unwrap_or(decal.y)
                };
                checker.push(
                    "decal-receiver",
                    Severity::Error,
                    format!("decal {slot}"),
                    message,
                    [decal.x, height, decal.z],
                );
            }
        }
    }
    if !checker.cancelled() {
        checker.check_curves(&surfaces);
    }
    if !checker.cancelled() {
        checker.check_rooms(&surfaces, &colliders);
    }
    if !checker.cancelled() {
        checker.check_spawn(&surfaces);
    }

    if !checker.cancelled() {
        construction::check(&mut checker);
        routes::check(&mut checker);
        seams::check(&mut checker);
    }
    let total_findings = checker.counts.values().map(|tally| tally.total).sum();
    let counts = checker
        .counts
        .iter()
        .map(|(check, tally)| ((*check).to_string(), *tally))
        .collect();
    let mut report = CheckReport {
        source: source.to_string(),
        level_id: level.id.clone(),
        validated,
        findings: checker.findings,
        counts,
        total_findings,
        suppressed: checker.suppressed,
    };
    report.findings.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.check.cmp(b.check))
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.message.cmp(&b.message))
    });
    report
}

/// One emitted triangle, reduced to what the checks read.
#[derive(Clone, Copy, Debug)]
struct Tri {
    key: SurfaceKey,
    points: [[f32; 3]; 3],
    normal: [f32; 3],
    centroid: [f32; 3],
    area: f32,
}

/// The checker's own state while one level is examined.
struct Checker<'a> {
    level: &'a LevelDef,
    findings: Vec<Finding>,
    suppressed: BTreeMap<String, usize>,
    counts: HashMap<&'static str, CheckTally>,
    cancel: Option<&'a AtomicBool>,
}

impl<'a> Checker<'a> {
    fn new(level: &'a LevelDef) -> Self {
        Self {
            level,
            findings: Vec::new(),
            suppressed: BTreeMap::new(),
            counts: HashMap::new(),
            cancel: None,
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel
            .is_some_and(|token| token.load(Ordering::Relaxed))
    }

    /// True when an intent annotation covers this heuristic position.
    fn annotated(&self, check: &str, x: f32, z: f32) -> bool {
        self.level
            .geometry_intent
            .iter()
            .any(|annotation| annotation.covers(check, x, z))
    }

    /// Records one finding, applying the caps and the intent annotations.
    fn push(
        &mut self,
        check: &'static str,
        severity: Severity,
        id: impl Into<String>,
        message: impl Into<String>,
        position: [f32; 3],
    ) {
        if severity == Severity::Warning && self.annotated(check, position[0], position[2]) {
            let entry = self.suppressed.entry(check.to_string()).or_insert(0);
            *entry = entry.saturating_add(1);
            return;
        }
        let tally = self.counts.entry(check).or_default();
        tally.total = tally.total.saturating_add(1);
        match severity {
            Severity::Error => tally.errors = tally.errors.saturating_add(1),
            Severity::Warning => tally.warnings = tally.warnings.saturating_add(1),
        }
        let count = tally.total;
        if count > MAX_FINDINGS_PER_CHECK {
            if count == MAX_FINDINGS_PER_CHECK.saturating_add(1) {
                self.findings.push(Finding {
                    check,
                    severity,
                    id: id.into(),
                    message: format!(
                        "more than {MAX_FINDINGS_PER_CHECK} `{check}` findings; the summary counts them all"
                    ),
                    position,
                    surfaces: Vec::new(),
                });
            }
            return;
        }
        self.findings.push(Finding {
            check,
            severity,
            id: id.into(),
            message: message.into(),
            position,
            surfaces: Vec::new(),
        });
    }

    /// Carries the two measured patches only when this call actually emitted
    /// a finding. Suppressed warnings and cap summaries never borrow a prior
    /// finding's surface highlights.
    fn push_surfaces(
        &mut self,
        check: &'static str,
        severity: Severity,
        id: impl Into<String>,
        message: impl Into<String>,
        triangles: [&Tri; 2],
    ) {
        let [first, second] = triangles;
        let previous = self.findings.len();
        self.push(check, severity, id, message, first.centroid);
        if self.findings.len() > previous
            && self
                .counts
                .get(check)
                .is_some_and(|tally| tally.total <= MAX_FINDINGS_PER_CHECK)
            && let Some(finding) = self.findings.last_mut()
        {
            finding.surfaces = vec![first.points, second.points];
        }
    }
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1].mul_add(b[2], -(a[2] * b[1])),
        a[2].mul_add(b[0], -(a[0] * b[2])),
        a[0].mul_add(b[1], -(a[1] * b[0])),
    ]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[2].mul_add(b[2], a[1].mul_add(b[1], a[0] * b[0]))
}

fn length3(value: [f32; 3]) -> f32 {
    dot3(value, value).sqrt()
}

fn normalized3(value: [f32; 3]) -> [f32; 3] {
    let length = length3(value);
    if !length.is_finite() || length <= 1.0e-12 {
        return [0.0, 0.0, 1.0];
    }
    [value[0] / length, value[1] / length, value[2] / length]
}

fn distance_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let d = sub3(a, b);
    dot3(d, d)
}

const fn usize_to_f32(value: usize) -> f32 {
    #[expect(
        clippy::as_conversions,
        clippy::cast_precision_loss,
        reason = "bounded grid indices"
    )] // bounded grid indices
    let converted = value as f32;
    converted
}
