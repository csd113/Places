//! Headless geometry and repair option dispatch, source selection and terminal output.

use super::{
    CheckReport, CheckTally, Finding, Marker, Severity, check_level, repair_main,
    repair_options_from_args,
};
use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::package::hash::sha256_hex;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

/// The CLI options of `--check-geometry`.
#[derive(Clone, Debug)]
pub struct CliOptions {
    /// Level path or id (`places_demo`, `levels/places_demo.json`, ...).
    pub level: String,
    /// Write the machine-readable report here, in addition to the human one.
    pub json: Option<PathBuf>,
    /// Write deterministic marker anchors (JSON) here.
    pub markers: Option<PathBuf>,
    /// Write a marker OBJ (a small cross per finding) here.
    pub markers_obj: Option<PathBuf>,
    /// Export engine-resolved static prop placements for the offline GLB audit.
    pub prop_instances: Option<PathBuf>,
    /// Treat warnings as a failing status.
    pub strict: bool,
    /// Print warnings in the human report too.
    pub verbose: bool,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            level: String::new(),
            json: None,
            markers: None,
            markers_obj: None,
            prop_instances: None,
            strict: false,
            verbose: true,
        }
    }
}

/// Parses the process arguments, or `None` when this is not a checker run.
///
/// # Errors
///
/// Returns a usage message for an unknown argument or a missing value.
pub fn options_from_args(args: &[String]) -> Result<Option<CliOptions>, String> {
    if !args.iter().any(|arg| arg == "--check-geometry") {
        return Ok(None);
    }
    let mut options = CliOptions::default();
    let mut index = 0usize;
    while let Some(arg) = args.get(index) {
        match arg.as_str() {
            "--check-geometry" => {}
            "--level" => {
                index = index.saturating_add(1);
                options.level = args
                    .get(index)
                    .cloned()
                    .ok_or_else(|| "--level needs a value".to_string())?;
            }
            "--json" => {
                index = index.saturating_add(1);
                options.json = Some(PathBuf::from(
                    args.get(index)
                        .cloned()
                        .ok_or_else(|| "--json needs a value".to_string())?,
                ));
            }
            "--markers" => {
                index = index.saturating_add(1);
                options.markers = Some(PathBuf::from(
                    args.get(index)
                        .cloned()
                        .ok_or_else(|| "--markers needs a value".to_string())?,
                ));
            }
            "--markers-obj" => {
                index = index.saturating_add(1);
                options.markers_obj = Some(PathBuf::from(
                    args.get(index)
                        .cloned()
                        .ok_or_else(|| "--markers-obj needs a value".to_string())?,
                ));
            }
            "--strict" => options.strict = true,
            "--prop-instances" => {
                index = index.saturating_add(1);
                options.prop_instances =
                    Some(PathBuf::from(args.get(index).cloned().ok_or_else(
                        || "--prop-instances needs a path".to_string(),
                    )?));
            }
            "--quiet" => options.verbose = false,
            other if other.starts_with("--") => {
                return Err(format!("unknown checker argument `{other}`"));
            }
            other => options.level = other.to_string(),
        }
        index = index.saturating_add(1);
    }
    if options.level.trim().is_empty() {
        return Err("--level needs an explicit source path or installed source id".to_string());
    }
    Ok(Some(options))
}

/// Reads an explicit JSON path or resolves a level id under `levels/`.
pub(super) fn resolve_source(level: &str) -> Result<(PathBuf, String), String> {
    let path = if level.to_ascii_lowercase().ends_with(".json") {
        PathBuf::from(level)
    } else {
        PathBuf::from(format!("levels/{level}.json"))
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok((path, text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("no level matched `{level}`"))
        }
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

/// Runs the checker end to end and returns the exit status.
///
/// # Errors
///
/// Returns a usage or file error, which the caller reports as status `2`.
// This is the CLI's own reporting path; there is no logger in a headless run.
#[expect(
    clippy::print_stderr,
    reason = "This is the CLI's own reporting path; there is no logger in a headless run."
)]
pub fn run(options: &CliOptions) -> Result<i32, String> {
    let (path, text) = resolve_source(&options.level)?;
    let mut level = match LevelDef::from_json(&text) {
        Ok(level) => level,
        Err(error) => {
            eprintln!("geometry check: {} does not parse: {error}", path.display());
            return Ok(2);
        }
    };
    let validation = crate::engine::loader::validate_level(&level);
    let validated = validation.is_ok();
    if let Err(error) = validation {
        // The loader rejected the level; still report every measurable defect
        // that can be read from the parsed document, but do not run the
        // preparation pass the game would.
        let mut report = CheckReport {
            source: path.display().to_string(),
            level_id: level.id.clone(),
            validated: false,
            findings: vec![Finding {
                check: "level-invalid",
                severity: Severity::Error,
                id: level.id.clone(),
                message: format!("loader validation rejected the level: {error}"),
                position: [0.0, 0.0, 0.0],
                surfaces: Vec::new(),
            }],
            counts: BTreeMap::from([(
                "level-invalid".to_string(),
                CheckTally {
                    errors: 1,
                    warnings: 0,
                    total: 1,
                },
            )]),
            total_findings: 1,
            suppressed: BTreeMap::new(),
        };
        let checked = check_level(&level, &path.display().to_string(), false);
        report.total_findings = report.total_findings.saturating_add(checked.total_findings);
        for (check, tally) in checked.counts {
            let entry = report.counts.entry(check).or_default();
            entry.errors = entry.errors.saturating_add(tally.errors);
            entry.warnings = entry.warnings.saturating_add(tally.warnings);
            entry.total = entry.total.saturating_add(tally.total);
        }
        report.findings.extend(checked.findings);
        report.suppressed = checked.suppressed;
        return finish(&report, options);
    }
    let catalog = crate::engine::assets::AssetCatalog::load_default();
    crate::map_compiler::prepare_level(&mut level, &catalog, None);
    if let Some(output) = &options.prop_instances {
        write_prop_instance_manifest(&level, &text, output)?;
    }
    let report = check_level(&level, &path.display().to_string(), validated);
    finish(&report, options)
}

/// Export only engine-resolved fixed placements; no GLB loading or map bake.
fn write_prop_instance_manifest(
    level: &LevelDef,
    source: &str,
    output: &std::path::Path,
) -> Result<(), String> {
    let surfaces = LevelSurfaces::new(level);
    let catalog = crate::engine::loader::PropCatalog::load_default();
    let root = crate::engine::props::resolve_prop_root().unwrap_or_else(|| PathBuf::from("assets"));
    let mut instances = Vec::new();
    let mut excluded = Vec::new();
    for (index, prop) in level.props.iter().enumerate() {
        let owner = format!(
            "props/{index}/{}",
            prop.id.as_deref().unwrap_or(&prop.model)
        );
        if prop.float.is_some() || prop.is_physics_movable() {
            excluded
                .push(serde_json::json!({"owner": owner, "reason": "live movable/floating pose"}));
            continue;
        }
        let Some(model) = catalog.get(&prop.model).model else {
            excluded.push(serde_json::json!({"owner": owner, "reason": "no static GLB model"}));
            continue;
        };
        let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
        instances.push(serde_json::json!({
            "owner": owner,
            "model": root.join(model),
            "matrix": prop.placement_matrix(base_y).to_cols_array(),
            "character_texture": prop.character_texture,
            "material_overrides": prop.material_overrides,
        }));
    }
    let document = serde_json::json!({"format": "places-prop-instances", "version": 1_u32,
        "level": level.id, "source_sha256": sha256_hex(source.as_bytes()),
        "instances": instances, "excluded": excluded});
    let payload = serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?;
    std::fs::write(output, payload)
        .map_err(|error| format!("cannot write {}: {error}", output.display()))
}

/// Prints and writes one report, returning the exit status.
// This is the CLI's own reporting path; there is no logger in a headless run.
#[expect(
    clippy::print_stdout,
    reason = "This is the CLI's own reporting path; there is no logger in a headless run."
)]
fn finish(report: &CheckReport, options: &CliOptions) -> Result<i32, String> {
    let status = report.exit_status(options.strict);
    if options.verbose || report.error_count() > 0 || report.capped_checks().next().is_some() {
        print!("{}", report.to_human(options.verbose));
    }
    if let Some(path) = &options.json {
        let json = report
            .to_json()
            .map_err(|error| format!("cannot serialize the report: {error}"))?;
        std::fs::write(path, json)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    if let Some(path) = &options.markers {
        let json = serde_json::to_string_pretty(&report.markers())
            .map_err(|error| format!("cannot serialize markers: {error}"))?;
        std::fs::write(path, json)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    if let Some(path) = &options.markers_obj {
        let obj = marker_obj(&report.markers());
        std::fs::write(path, obj)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    Ok(status)
}

/// A tiny OBJ of axis-aligned crosses, one per marker.
fn marker_obj(markers: &[Marker]) -> String {
    let mut out = String::from("# places geometry-check markers\n");
    if markers.is_empty() {
        return out;
    }
    for marker in markers {
        let size = 0.2_f32;
        let anchor = [marker.x, marker.y, marker.z];
        for axis in 0..3usize {
            let mut low = anchor;
            let mut high = anchor;
            if let Some(slot) = low.get_mut(axis) {
                *slot -= size;
            }
            if let Some(slot) = high.get_mut(axis) {
                *slot += size;
            }
            let _formatted_v = writeln!(out, "v {} {} {}", low[0], low[1], low[2]);
            let _formatted_v_2 = writeln!(out, "v {} {} {}", high[0], high[1], high[2]);
        }
    }
    for line in 0..markers.len() {
        let base = line.saturating_mul(6).saturating_add(1);
        let _formatted_l_base = writeln!(out, "l {base} {}", base.saturating_add(1));
        let _formatted_l = writeln!(
            out,
            "l {} {}",
            base.saturating_add(2),
            base.saturating_add(3)
        );
        let _formatted_l_2 = writeln!(
            out,
            "l {} {}",
            base.saturating_add(4),
            base.saturating_add(5)
        );
    }
    out
}

/// Prints a usage error and ends the process with the documented status `2`.
///
/// Kept with the checker's process-exit path so the narrow `exit` allow stays
/// in one place.
#[expect(
    clippy::exit,
    clippy::print_stderr,
    reason = "The headless CLI reports usage on stderr and exits with its command-line failure code."
)]
pub fn exit_usage(error: &str) -> ! {
    eprintln!("geometry check: {error}");
    std::process::exit(2);
}

/// Rewrites `--check-geometry` runs as the process exit point.
///
/// # Errors
///
/// Returns the usage or IO error, reported as status `2`.
// `std::process::exit` is the correct way for a CLI mode to end the process
// from inside `main`; this one narrow allow keeps the crate-wide `exit` lint
// for every other path.
#[expect(
    clippy::print_stderr,
    reason = "`std::process::exit` is the correct way for a CLI mode to end the process from inside `main`; this one narrow allow keeps the crate-wide `exit` lint for every other path."
)]
pub fn main(options: &CliOptions) -> Result<(), Box<dyn std::error::Error>> {
    match run(options) {
        Ok(status) => std::process::exit(status),
        Err(error) => {
            eprintln!("geometry check: {error}");
            std::process::exit(2);
        }
    }
}

/// Runs the headless geometry CLI modes, which must precede any SDL or wgpu
/// bootstrap: `--check-geometry` and `--repair-geometry` exit the process
/// themselves, and a malformed option exits with usage.
///
/// # Errors
/// Returns a geometry-check error without creating a window.
pub fn dispatch_cli(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    match options_from_args(args) {
        Ok(Some(options)) => return main(&options),
        Ok(None) => {}
        Err(error) => exit_usage(&error),
    }
    match repair_options_from_args(args) {
        Ok(Some(options)) => return repair_main(&options),
        Ok(None) => {}
        Err(error) => exit_usage(&error),
    }
    Ok(())
}
