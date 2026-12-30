//! `places-editor compile`: the offline Places map compiler.
//!
//! Explicit workflow only: edit source -> compile changed content -> launch.
//! Building never happens inside `cargo run`, `build.rs`, `cargo check` or the
//! player. See `docs/MAP_COMPILER.md` for the workflow and package contract.
//!
//! Exit codes: `0` success, `1` operation failure, `2` usage error, `130` interrupted.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::map_compiler::{self as compiler, BuildRequest};
use compiler::progress::{Failure, Mode, Session};

use super::{
    job::{self, Operation},
    package_debug,
};

const USAGE: &str = "\
places-editor compile: build and inspect Places map packages (.placesmap)

USAGE:
  places-editor compile build <source.json|project> [--level <id>] [--out <package>]
                       [--asset-root <dir>] [--workers N] [--force] [--compact]
                       [--progress auto|plain|off] [--json|--events]
  places-editor compile export-project <project> --out <project.placesmap> [build options]
  places-editor compile import-project <project.placesmap> --out <NEW-project-folder> [--json|--events]
  places-editor compile check-project <project> [--json|--events] [--asset-root <dir>]
  places-editor compile validate <package> [--asset-root <dir>] [--json]
  places-editor compile inspect <package> [--json]
  places-editor compile verify <source.json|project> [--level <id>] --package <package> [--asset-root <dir>] [--json]
                       [--require-current]
  places-editor compile verify-project <project> --package <package> [--asset-root <dir>] [--json]
                       [--require-current]
  places-editor compile --debug repack <package> <new-package> <deflate-level 1..9>
  places-editor compile --help | --version

OPTIONS:
  --level <id>        Select a declared project level (default: entry_level).
  --asset-root <dir>  Asset root holding catalog.json (default: PLACES_ASSET_ROOT
                      or the discovered assets directory).
  --require-current   verify/verify-project: exit 1 when the package is not current for the
                      source (the gate that keeps shipped packages from going
                      stale unnoticed).
  --workers N         Shared CPU budget for this run; 1 forces the serial path.
                      Capped at 12; defaults to available CPU parallelism.
                      Also read from PLACES_TOOL_WORKERS; the flag wins.
  --out <path>        Build output package.
                      Build default: the source's sibling .placesmap.
  --compact           build/export-project: smaller lossless delivery archive.
  --force             Fresh build. Bypass package and navigation reuse
                      (including project members). Normal builds reuse verified work.
  --json              Machine-readable result on stdout.
  --events            build/export/import/check: versioned NDJSON progress/result on stdout.
                      Stdin accepts {\"command\":\"cancel\"}; EOF cancels safely.
  --progress <mode>   Build feedback on stderr (default: auto). Auto redraws on
                      a capable terminal; redirected/CI output is plain text.
                      Plain always logs stages; off suppresses progress.
";

/// Runs the headless compiler with the arguments following `compile`.
///
/// Call at process startup before creating worker threads, so asset-root
/// selection is pinned before shared engine asset discovery begins.
#[must_use = "use the compiler exit status to report the command outcome"]
#[expect(
    clippy::print_stderr,
    reason = "Top-level CLI diagnostics and usage errors are written to stderr."
)]
pub fn run(args: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    crate::engine::logging::diagnostics_to_stderr();
    let parsed_arguments: Result<Vec<String>, CliError> = args
        .map(|argument| {
            argument.into_string().map_err(|invalid_argument| {
                CliError::Usage(format!(
                    "a command-line argument is not valid UTF-8 ({} encoded bytes)",
                    invalid_argument.len()
                ))
            })
        })
        .collect();
    let machine = parsed_arguments
        .as_ref()
        .is_ok_and(|arguments| arguments.iter().any(|argument| argument == "--events"));
    match parsed_arguments.and_then(|arguments| dispatch(&arguments)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Usage(message)) => {
            emit_failure(machine, compiler::events::Outcome::Failed, &message);
            eprintln!("places-editor compile: {message}");
            eprintln!();
            eprint!("{USAGE}");
            ExitCode::from(2)
        }
        Err(CliError::Failure(message)) => {
            emit_failure(machine, compiler::events::Outcome::Failed, &message);
            eprintln!("places-editor compile: {message}");
            ExitCode::FAILURE
        }
        Err(CliError::Interrupted(message)) => {
            emit_failure(machine, compiler::events::Outcome::Cancelled, &message);
            eprintln!("places-editor compile: {message}");
            ExitCode::from(130)
        }
    }
}

fn emit_failure(machine: bool, outcome: compiler::events::Outcome, message: &str) {
    if machine {
        let _emitted = compiler::events::emit(&compiler::events::Event::Finished {
            outcome,
            report: None,
            message: Some(message.into()),
        });
    }
}

enum CliError {
    Usage(String),
    Failure(String),
    Interrupted(String),
}

fn dispatch_debug(args: &[String]) -> Result<(), CliError> {
    let result = match args {
        [mode, input, output, level] if mode == "repack" => {
            let deflate_level = level
                .parse::<i64>()
                .ok()
                .filter(|value| (1..=9).contains(value))
                .ok_or_else(|| CliError::Usage("Deflate level must be 1 through 9".into()))?;
            package_debug::repack(Path::new(input), Path::new(output), deflate_level)
        }
        _ => {
            return Err(CliError::Usage(
                "Expected a debug mode and its exact operands".into(),
            ));
        }
    };
    result.map_err(|error| CliError::Failure(error.to_string()))
}

impl From<Failure> for CliError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Failed(message) => Self::Failure(message),
            Failure::Cancelled(message) => Self::Interrupted(message),
        }
    }
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self::Failure(message)
    }
}

enum StorageProfile {
    Balanced,
    Compact,
}

struct Options {
    level: Option<String>,
    asset_root: Option<PathBuf>,
    workers: usize,
    json: bool,
    events: bool,
    require_current: bool,
    storage_profile: StorageProfile,
    progress: Mode,
}

fn parse_options(args: &[String]) -> Result<Options, CliError> {
    let mut options = Options {
        level: None,
        asset_root: None,
        workers: 0,
        json: false,
        events: false,
        require_current: false,
        storage_profile: StorageProfile::Balanced,
        progress: Mode::Auto,
    };
    let mut index = 0;
    while index < args.len() {
        match args.get(index).map(String::as_str) {
            Some("--level") => {
                options.level = Some(
                    args.get(index.saturating_add(1))
                        .ok_or_else(|| CliError::Usage("--level needs an ID".into()))?
                        .clone(),
                );
                index = index.saturating_add(2);
            }
            Some("--progress") => {
                options.progress = progress_mode(args.get(index.saturating_add(1)))?;
                index = index.saturating_add(2);
            }
            Some("--asset-root") => {
                let Some(next) = index.checked_add(1) else {
                    return Err(CliError::Usage(
                        "--asset-root needs a directory".to_string(),
                    ));
                };
                let value = args
                    .get(next)
                    .ok_or_else(|| CliError::Usage("--asset-root needs a directory".to_string()))?;
                options.asset_root = Some(PathBuf::from(value));
                index = index.saturating_add(2);
            }
            Some("--workers") => {
                let value = args
                    .get(index.saturating_add(1))
                    .ok_or_else(|| CliError::Usage("--workers needs a count".to_string()))?;
                options.workers = value.parse::<usize>().map_err(|error| {
                    CliError::Usage(format!("invalid --workers value '{value}': {error}"))
                })?;
                if options.workers == 0 {
                    return Err(CliError::Usage("--workers must be at least 1".to_string()));
                }
                index = index.saturating_add(2);
            }
            Some("--json") => {
                options.json = true;
                index = index.saturating_add(1);
            }
            Some("--events") => {
                options.events = true;
                index = index.saturating_add(1);
            }
            Some("--compact") => {
                options.storage_profile = StorageProfile::Compact;
                index = index.saturating_add(1);
            }
            Some("--require-current") => {
                options.require_current = true;
                index = index.saturating_add(1);
            }
            Some("--force") => {
                index = index.saturating_add(1);
            }
            Some("--out" | "--package") => {
                if args.get(index.saturating_add(1)).is_none() {
                    return Err(CliError::Usage(format!(
                        "{} needs a value",
                        args.get(index).map_or("option", String::as_str)
                    )));
                }
                index = index.saturating_add(2);
            }
            Some(other) => return Err(CliError::Usage(format!("unexpected argument '{other}'"))),
            None => break,
        }
    }
    if options.workers == 0 {
        options.workers = std::env::var("PLACES_TOOL_WORKERS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| *value > 0)
            .unwrap_or_else(|| {
                std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
            });
    }
    options.workers = options.workers.min(compiler::MAX_WORKERS);
    Ok(options)
}

fn progress_mode(value: Option<&String>) -> Result<Mode, CliError> {
    match value.map(String::as_str) {
        Some("auto") => Ok(Mode::Auto),
        Some("plain") => Ok(Mode::Plain),
        Some("off") => Ok(Mode::Off),
        _ => Err(CliError::Usage(
            "--progress needs auto, plain or off".into(),
        )),
    }
}

#[expect(clippy::too_many_lines, reason = "one cohesive command dispatcher")] // one cohesive command dispatcher
#[expect(
    clippy::print_stdout,
    reason = "Human-readable command results are written to stdout."
)]
fn dispatch(args: &[String]) -> Result<(), CliError> {
    let Some(command) = args.first().map(String::as_str) else {
        return Err(CliError::Usage("no command given".to_string()));
    };
    match command {
        "--help" | "-h" | "help" => {
            print!("{USAGE}");
            return Ok(());
        }
        "--version" | "-V" => {
            println!("{}", compiler::COMPILER_NAME);
            return Ok(());
        }
        "--debug" => return dispatch_debug(args.get(1..).unwrap_or_default()),
        _ => {}
    }
    let rest = args.get(1..).unwrap_or_default();
    // Split positional operands from options in any order.
    let mut positional: Vec<&String> = Vec::new();
    let mut option_args: Vec<String> = Vec::new();
    let known_with_value = [
        "--asset-root",
        "--workers",
        "--out",
        "--package",
        "--progress",
        "--level",
    ];
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        if matches!(
            arg.as_str(),
            "--json" | "--force" | "--require-current" | "--events" | "--compact"
        ) {
            option_args.push(arg.clone());
        } else if known_with_value.contains(&arg.as_str()) {
            option_args.push(arg.clone());
            let value = it
                .next()
                .ok_or_else(|| CliError::Usage(format!("{arg} needs a value")))?;
            option_args.push(value.clone());
        } else if arg.starts_with("--") {
            return Err(CliError::Usage(format!("unexpected argument '{arg}'")));
        } else {
            positional.push(arg);
        }
    }
    let options = parse_options(&option_args)?;
    if options.require_current && !matches!(command, "verify" | "verify-project") {
        return Err(CliError::Usage(
            "--require-current needs verify or verify-project".into(),
        ));
    }
    if !matches!(command, "build" | "export-project" | "import-project")
        && option_value(&option_args, "--out").is_some()
    {
        return Err(CliError::Usage(
            "--out needs build, export-project or import-project".into(),
        ));
    }
    if !matches!(command, "verify" | "verify-project")
        && option_value(&option_args, "--package").is_some()
    {
        return Err(CliError::Usage(
            "--package needs verify or verify-project".into(),
        ));
    }
    if matches!(options.storage_profile, StorageProfile::Compact)
        && !matches!(command, "build" | "export-project")
    {
        return Err(CliError::Usage(
            "--compact supports build and export-project".into(),
        ));
    }
    if options.events
        && (!matches!(
            command,
            "build" | "export-project" | "import-project" | "check-project"
        ) || options.json)
    {
        return Err(CliError::Usage(
            "--events supports build/export/import/check and cannot be combined with --json".into(),
        ));
    }
    if options.level.is_some() && !matches!(command, "build" | "verify") {
        return Err(CliError::Usage(
            "--level is only supported by build and verify".into(),
        ));
    }
    match command {
        "build" | "export-project" | "import-project" | "check-project" => {
            let [input] = positional.as_slice() else {
                return Err(CliError::Usage(format!("{command} needs one source path")));
            };
            let mut source = PathBuf::from(input.as_str());
            let out = if command == "check-project" {
                source = crate::engine::project::ProjectFolder::resolve_manifest(&source)?.0;
                source.clone()
            } else if let Some(output) = option_value(&option_args, "--out") {
                PathBuf::from(output)
            } else if command == "build" {
                compiler::project::output_path(&source, options.level.as_deref())?
            } else {
                return Err(CliError::Usage(format!(
                    "{command} requires explicit --out"
                )));
            };
            let asset_root = compiler::resolve_asset_root(options.asset_root.as_deref())?;
            crate::engine::paths::configure_assets(&asset_root)?;
            let request = BuildRequest {
                source,
                project_level: options.level,
                out,
                asset_root,
                workers: options.workers,
                force: option_args.iter().any(|arg| arg == "--force"),
                compact: matches!(options.storage_profile, StorageProfile::Compact),
            };
            let operation = match command {
                "export-project" => Operation::Export {
                    expected_index: None,
                },
                "import-project" => Operation::Recover,
                "check-project" => Operation::Check,
                _ => Operation::Build,
            };
            if options.events {
                let report = compiler::events::build(&request, operation)?;
                compiler::events::emit(&compiler::events::Event::Finished {
                    outcome: compiler::events::Outcome::Success,
                    report: Some(Box::new(report)),
                    message: None,
                })?;
                return Ok(());
            }
            let session = Session::start(options.progress)?;
            let report = job::execute(&request, operation, session.context())?;
            if options.json {
                print_json(&report)?;
            } else if command == "check-project" {
                println!("Validated all project sources. No files changed.");
            } else {
                println!(
                    "{} {} -> {} ({} bytes, {:.0} ms)",
                    if report.rebuilt { "built" } else { "current" },
                    report.source,
                    report.out,
                    report.bytes,
                    report.millis
                );
                for decision in &report.cache_decisions {
                    println!(
                        "  cache {} {}: {}",
                        decision.stage,
                        decision.status,
                        decision.reasons.join("; ")
                    );
                }
                for warning in &report.warnings {
                    println!("  note: {warning}");
                }
            }
            Ok(())
        }
        "validate" => {
            if let Some(root) = options.asset_root.as_deref() {
                crate::engine::paths::configure_assets(root)?;
            }
            let [package] = positional.as_slice() else {
                return Err(CliError::Usage("validate needs one package path".into()));
            };
            let report = compiler::validate(&PathBuf::from(package.as_str()))?;
            if options.json {
                print_json(&report)?;
            } else {
                println!(
                    "valid {} ({}), {} entries, {} dependencies{}",
                    report.id,
                    report.name,
                    report.entries,
                    report.dependencies,
                    if report.dependencies_intact {
                        ""
                    } else {
                        " (some dependencies changed)"
                    }
                );
            }
            Ok(())
        }
        "inspect" => {
            let [package] = positional.as_slice() else {
                return Err(CliError::Usage("inspect needs one package path".into()));
            };
            let manifest = compiler::inspect(&PathBuf::from(package.as_str()))?;
            let descriptor =
                crate::engine::package::release::inspect(&PathBuf::from(package.as_str()))?;
            if options.json {
                let mut inspection =
                    serde_json::to_value(&manifest).map_err(|error| error.to_string())?;
                let _old = inspection
                    .as_object_mut()
                    .ok_or_else(|| "Invalid inspection".to_string())?
                    .insert(
                        "descriptor".into(),
                        serde_json::to_value(&descriptor).map_err(|error| error.to_string())?,
                    );
                print_json(&inspection)?;
            } else {
                println!("{} ({}) by {}", manifest.name, manifest.id, manifest.author);
                println!(
                    "package {} release {} built for Places {} content {}",
                    descriptor.package_id,
                    descriptor.package_version,
                    descriptor.places_version,
                    descriptor.content_hash
                );
                println!(
                    "format {}, created by {}",
                    manifest.package_format, manifest.created_by
                );
                println!("fingerprint {}", manifest.compiler_fingerprint);
                println!("capabilities {}", manifest.required_capabilities.join(","));
                for (name, role) in manifest.world.records() {
                    println!("world {role} {name}");
                }
                for entry in &manifest.entries {
                    println!("  {} {} ({} bytes)", entry.role, entry.name, entry.bytes);
                }
                for dependency in &manifest.dependencies {
                    println!(
                        "dependency {:?} {} ({} bytes)",
                        dependency.kind, dependency.path, dependency.bytes
                    );
                }
            }
            Ok(())
        }
        "verify" | "verify-project" => {
            let [source] = positional.as_slice() else {
                return Err(CliError::Usage(format!("{command} needs one source path")));
            };
            let package = option_value(&option_args, "--package")
                .ok_or_else(|| CliError::Usage(format!("{command} needs --package <package>")))?;
            let asset_root = compiler::resolve_asset_root(options.asset_root.as_deref())?;
            crate::engine::paths::configure_assets(&asset_root)?;
            let session = Session::start(Mode::Off)?;
            let source_path = std::path::Path::new(source.as_str());
            let package_path = std::path::Path::new(&package);
            if command == "verify-project" {
                let project =
                    job::verify_project(source_path, package_path, &asset_root, session.context())?;
                if options.json {
                    print_json(&project)?;
                } else {
                    let status = if !project.integrity_valid {
                        "invalid"
                    } else if project.current {
                        "current"
                    } else {
                        "stale"
                    };
                    println!("{status} project {package}");
                    for difference in &project.source_differences {
                        println!("  {difference}");
                    }
                    for report in &project.members {
                        print_verify_report(report, true);
                    }
                }
                if options.require_current
                    && let Some(difference) = project.source_differences.first()
                {
                    return Err(CliError::Failure(format!("{package}: {difference}")));
                }
                for report in &project.members {
                    require_current(report, options.require_current, true)?;
                }
            } else {
                let report = job::verify(
                    source_path,
                    options.level.as_deref(),
                    package_path,
                    &asset_root,
                    session.context(),
                )?;
                if options.json {
                    print_json(&report)?;
                } else {
                    print_verify_report(&report, false);
                }
                require_current(&report, options.require_current, false)?;
            }
            Ok(())
        }
        other => Err(CliError::Usage(format!("unknown command '{other}'"))),
    }
}

#[expect(
    clippy::print_stdout,
    reason = "The human-readable package verification report is written to stdout."
)]
fn print_verify_report(report: &compiler::VerifyReport, show_member: bool) {
    let status = if report.current { "current" } else { "stale" };
    if show_member {
        println!("{status} {} ({})", report.package, report.id);
    } else {
        println!("{status} {}", report.package);
    }
    for difference in &report.differences {
        println!("  {difference}");
    }
}

fn require_current(
    report: &compiler::VerifyReport,
    required: bool,
    show_member: bool,
) -> Result<(), CliError> {
    if required && !report.current {
        let source = if show_member {
            format!("{} ({})", report.source, report.id)
        } else {
            report.source.clone()
        };
        return Err(CliError::Failure(format!(
            "{} is stale for {source}: {}",
            report.package,
            report.differences.join("; ")
        )));
    }
    Ok(())
}

fn option_value(args: &[String], name: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg == name)?;
    args.get(index.saturating_add(1)).cloned()
}

#[expect(
    clippy::print_stdout,
    reason = "The machine-readable JSON response is written to stdout."
)]
fn print_json<T: serde::Serialize>(value: &T) -> Result<(), CliError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| CliError::Failure(format!("could not serialize result: {error}")))?;
    println!("{text}");
    Ok(())
}
