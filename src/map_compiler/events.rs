//! Versioned newline-delimited JSON for editor/compiler subprocesses.
//!
//! Stdout contains only events; diagnostics stay on stderr. Stdin accepts one
//! `{"command":"cancel"}` line. Closing stdin also requests safe cancellation.

use std::io::{self, BufRead as _, Read as _, Write as _};
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::progress::{Session, Snapshot};
use super::{BuildReport, BuildRequest};

pub const PROTOCOL: u32 = 1;

// An optional, versioned stderr record keeps protocol 1 stdout compatible
// with existing tools (including clients denying unknown fields).
pub(crate) const LOCATION_PREFIX: &str = "[places-bake-locations-v1] ";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Locations {
    pub level: String,
    pub level_hash: String,
    pub coverage: crate::engine::lighting::transport::rtx_bake::CoverageFailure,
}

pub(super) fn describe_failure(
    (level, level_hash): (&crate::engine::level::LevelDef, &str),
    message: &mut String,
    mut coverage: crate::engine::lighting::transport::rtx_bake::CoverageFailure,
) {
    use std::fmt::Write as _;
    message.push_str("\nGPU coverage incomplete. Cause unknown. No individual light implicated.");
    if let Some([lo, hi]) = coverage.bounds {
        let _written = write!(message, "\nAffected bounds {lo:.2?} to {hi:.2?} m");
    }
    if coverage.samples.is_empty() {
        message.push_str("\nNo individual missing writes could be localized.");
        return;
    }
    for point in &mut coverage.samples {
        let [x, y, z] = point.position;
        if point.room.is_none() {
            // Only attach an unambiguous containing room. This is context,
            // not an assertion that a surface belongs to that room's shell.
            point.room = super::activity::unique_room(&level.rooms, point.position);
        }
        let _written = write!(
            message,
            "\n{} #{} at [{x:.3}, {y:.3}, {z:.3}] m, batch {} [{}..{})",
            point.pass, point.index, point.batch, point.first, point.end
        );
        if let Some(i) = point.room {
            let _room = write!(message, ", Room{}", i.saturating_add(1));
        }
        if let Some(i) = point.surface {
            let _triangle = write!(message, ", triangle {i}");
        }
    }
    if super::progress::observed() {
        let report = Locations {
            level: level.id.clone(),
            level_hash: level_hash.into(),
            coverage,
        };
        if let Ok(record) = serde_json::to_string(&report) {
            let _written = writeln!(io::stderr().lock(), "{LOCATION_PREFIX}{record}");
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Started {
        protocol: u32,
        source: String,
        output: String,
    },
    Progress(Progress),
    Finished {
        outcome: Outcome,
        #[serde(skip_serializing_if = "Option::is_none")]
        report: Option<Box<BuildReport>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    pub variant: String,
    pub stage: String,
    pub elapsed_millis: u64,
    pub work: Option<Work>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Work {
    pub completed: usize,
    pub total: usize,
    pub unit: String,
}

impl From<Snapshot> for Progress {
    fn from(snapshot: Snapshot) -> Self {
        Self {
            source: snapshot.source,
            variant: snapshot.variant,
            stage: snapshot.stage,
            elapsed_millis: u64::try_from(snapshot.elapsed.as_millis()).unwrap_or(u64::MAX),
            work: snapshot.work.map(|work| Work {
                completed: work.completed,
                total: work.total,
                unit: work.unit.into(),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Failed,
    Cancelled,
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
enum Control {
    Cancel,
}

pub(super) enum Failure {
    Failed(String),
    Cancelled,
}

pub(super) fn emit(event: &Event) -> Result<(), String> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, event)
        .map_err(|error| format!("could not write compiler event: {error}"))?;
    output
        .write_all(b"\n")
        .and_then(|()| output.flush())
        .map_err(|error| format!("could not flush compiler event: {error}"))
}

pub(super) fn build(
    request: &BuildRequest,
    operation: &str,
    compact: bool,
    expected_index: Option<&str>,
) -> Result<BuildReport, Failure> {
    emit(&Event::Started {
        protocol: PROTOCOL,
        source: request.source.display().to_string(),
        output: request.out.display().to_string(),
    })
    .map_err(Failure::Failed)?;
    let session = Session::start_observed().map_err(Failure::Failed)?;
    let cancellation = session.cancellation_token();
    // Stdin has no other use in machine mode. This reader may remain blocked
    // until process exit; it owns only the cancellation token, never the build.
    let _control = std::thread::Builder::new()
        .name("compiler-control".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            loop {
                let mut line = Vec::new();
                let count = input.by_ref().take(1025).read_until(b'\n', &mut line);
                match count {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line.len() > 1024 => break,
                    Ok(_) => {
                        if matches!(
                            serde_json::from_slice::<Control>(&line),
                            Ok(Control::Cancel)
                        ) {
                            break;
                        }
                    }
                }
            }
            cancellation.store(true, Ordering::Relaxed);
        })
        .map_err(|error| Failure::Failed(format!("could not start compiler control: {error}")))?;
    let result = std::thread::scope(|scope| {
        let build = scope.spawn(|| match operation {
            "export-project" => {
                super::distribution::export_with_expectation(request, expected_index)
            }
            "open-project-package" => super::distribution::recover_for_editor(request),
            "check-project" => super::distribution::check(request),
            "import-project" => super::distribution::recover(request),
            "optimize-storage" if compact => super::storage::optimize_compact(request),
            "optimize-storage" => super::storage::optimize(request),
            _ => super::build(request),
        });
        let mut stream_error = None;
        while !build.is_finished() {
            if let Some((snapshot, level)) = session.event_snapshot() {
                let progress = Progress::from(snapshot);
                if let Some(source) = level {
                    super::activity::emit(&source, &progress);
                }
                if let Err(error) = emit(&Event::Progress(progress)) {
                    session.cancel();
                    stream_error = Some(error);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let completed = build
            .join()
            .unwrap_or_else(|_| Err("compiler worker stopped unexpectedly".into()));
        stream_error.map_or(completed, Err)
    });
    match result {
        // Publication may have completed immediately before cancellation. Its
        // successful report remains authoritative; never label valid output stale.
        Ok(report) => Ok(report),
        Err(_) if session.interrupted() => Err(Failure::Cancelled),
        Err(error) => Err(Failure::Failed(error)),
    }
}
