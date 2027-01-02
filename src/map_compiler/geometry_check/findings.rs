//! Structured findings, markers, totals and human and JSON reports.

use super::MAX_FINDINGS_PER_CHECK;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Stable format id written into the machine-readable report.
pub const CHECK_FORMAT: &str = "places-geometry-check";
/// Report schema version; bumped when a field changes meaning.
pub const CHECK_VERSION: u32 = 1;

/// How serious a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Severity {
    /// A confirmed defect.
    Error,
    /// A heuristic warning; may be intentional and can be annotated.
    Warning,
}

impl Severity {
    /// Lower-case name used in the reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// One reported finding: its check, severity, element id and a locatable
/// position.
#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    /// Stable check id, e.g. `duplicate-surface`.
    pub check: &'static str,
    /// `error` or `warning`.
    pub severity: Severity,
    /// The element the finding belongs to (`wall 3`, `room 2`, `pillar 0`, ...).
    pub id: String,
    /// Human-readable explanation, including the numbers that proved it.
    pub message: String,
    /// Anchor position for the finding, world `(x, y, z)`.
    pub position: [f32; 3],
    /// Optional measured surface triangles for editor highlights. Empty for
    /// non-surface diagnostics; additive in checker protocol version 1.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub surfaces: Vec<[[f32; 3]; 3]>,
}

/// One reproducible marker anchor, for a viewer or an overlay.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Marker {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// Full counts for one check, including findings omitted from the retained
/// detail list by `MAX_FINDINGS_PER_CHECK`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckTally {
    pub errors: usize,
    pub warnings: usize,
    pub total: usize,
}

/// Everything one checker run found.
#[derive(Clone, Debug)]
pub struct CheckReport {
    /// Where the level was read from (a path, or a labelled embedded source).
    pub source: String,
    /// The level's own `id`.
    pub level_id: String,
    /// Whether the loader's own validation accepted the level.
    pub validated: bool,
    /// Every retained finding, in deterministic order. A capped check keeps its
    /// first `MAX_FINDINGS_PER_CHECK` findings plus one explicit summary.
    pub findings: Vec<Finding>,
    /// Full per-check counts, including detail omitted from `findings`.
    pub counts: BTreeMap<String, CheckTally>,
    /// Full finding count across every check, before the detail cap.
    pub total_findings: usize,
    /// How many findings were suppressed by a `geometry_intent` annotation.
    pub suppressed: BTreeMap<String, usize>,
}

impl CheckReport {
    /// Confirmed defects.
    #[must_use]
    pub fn error_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity == Severity::Error)
            .count()
    }

    /// Heuristic warnings.
    #[must_use]
    pub fn warning_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity == Severity::Warning)
            .count()
    }

    /// Confirmed defects across every check, including omitted detail.
    #[must_use]
    pub fn total_error_count(&self) -> usize {
        self.counts.values().map(|tally| tally.errors).sum()
    }

    /// Heuristic warnings across every check, including omitted detail.
    #[must_use]
    pub fn total_warning_count(&self) -> usize {
        self.counts.values().map(|tally| tally.warnings).sum()
    }

    /// Checks whose detail list was capped by `MAX_FINDINGS_PER_CHECK`.
    pub fn capped_checks(&self) -> impl Iterator<Item = (&str, usize)> {
        self.counts
            .iter()
            .filter(|(_, tally)| tally.total > MAX_FINDINGS_PER_CHECK)
            .map(|(check, tally)| (check.as_str(), tally.total))
    }

    /// The process exit status the report implies.
    #[must_use]
    pub fn exit_status(&self, strict: bool) -> i32 {
        i32::from(self.error_count() > 0 || (strict && self.warning_count() > 0))
    }

    /// Marker anchors for every finding (errors first).
    #[must_use]
    pub fn markers(&self) -> Vec<Marker> {
        self.findings
            .iter()
            .map(|finding| Marker {
                x: finding.position[0],
                y: finding.position[1],
                z: finding.position[2],
            })
            .collect()
    }

    /// The human-readable report.
    #[must_use]
    pub fn to_human(&self, verbose: bool) -> String {
        let mut out = String::new();
        let _formatted_geometry_check = writeln!(
            out,
            "geometry check: {} ({}){}",
            self.level_id,
            self.source,
            if self.validated {
                ""
            } else {
                " [loader validation failed]"
            }
        );
        for (check, tally) in &self.counts {
            let _formatted_check_errors = writeln!(
                out,
                "  {check}: {} error(s), {} warning(s)",
                tally.errors, tally.warnings
            );
        }
        for (check, count) in &self.suppressed {
            if *count > 0 {
                let _formatted_check_count =
                    writeln!(out, "  {check}: {count} suppressed by geometry_intent");
            }
        }
        let capped: Vec<String> = self
            .capped_checks()
            .map(|(check, total)| {
                format!("{check} ({total}; first {MAX_FINDINGS_PER_CHECK} retained plus a summary)")
            })
            .collect();
        if !capped.is_empty() {
            let _formatted_capped = writeln!(
                out,
                "  detail capped for: {}; totals above count every finding",
                capped.join(", ")
            );
        }
        for finding in &self.findings {
            if !verbose && finding.severity == Severity::Warning {
                continue;
            }
            let _formatted_record = writeln!(
                out,
                "{} [{}] {}: {} @ ({:.3}, {:.3}, {:.3})",
                match finding.severity {
                    Severity::Error => "ERROR  ",
                    Severity::Warning => "WARNING",
                },
                finding.check,
                finding.id,
                finding.message,
                finding.position[0],
                finding.position[1],
                finding.position[2]
            );
        }
        let _formatted_summary_error = writeln!(
            out,
            "summary: {} finding(s), {} error(s), {} warning(s), {} retained detail record(s){}",
            self.total_findings,
            self.total_error_count(),
            self.total_warning_count(),
            self.findings.len(),
            if self.suppressed.values().sum::<usize>() > 0 {
                ", some warnings suppressed by intent annotations"
            } else {
                ""
            }
        );
        out
    }

    /// The machine-readable report.
    ///
    /// # Errors
    ///
    /// Returns the `serde_json` error if the report cannot be serialized,
    /// which cannot happen for finite geometry; callers may treat it as fatal.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        let checks = self
            .counts
            .iter()
            .map(|(check, tally)| {
                (
                    check.clone(),
                    serde_json::json!({
                        "errors": tally.errors,
                        "warnings": tally.warnings,
                        "findings": tally.total,
                        "retained": self
                            .findings
                            .iter()
                            .filter(|finding| finding.check == check)
                            .count(),
                    }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        let capped = self
            .capped_checks()
            .map(|(check, total)| (check.to_string(), serde_json::Value::from(total)))
            .collect::<serde_json::Map<_, _>>();
        let report = serde_json::json!({
            "format": CHECK_FORMAT,
            "version": CHECK_VERSION,
            "level": { "id": self.level_id, "source": self.source, "validated": self.validated },
            "summary": {
                "errors": self.total_error_count(),
                "warnings": self.total_warning_count(),
                "findings": self.total_findings,
                "total_errors": self.total_error_count(),
                "total_warnings": self.total_warning_count(),
                "total_findings": self.total_findings,
                "retained_findings": self.findings.len(),
                "detail_capped_checks": capped,
                "checks": checks,
                "suppressed": self.suppressed,
            },
            "findings": self.findings,
            "markers": self.markers(),
        });
        serde_json::to_string_pretty(&report)
    }
}
