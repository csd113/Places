//! On-demand analysis and source-guarded, individually previewed corrections.

use std::sync::Arc;

use crate::editor::actions::Popup;
use crate::editor::ui::Action;
use crate::editor::{App, safety};

impl App {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "This handler owns only its contextual commands; other commands return to the exhaustive application dispatcher."
    )]
    pub(in crate::editor) fn safety_action(&mut self, action: Action) -> Result<bool, String> {
        match action {
            Action::Safety => {
                self.navigation.cancel();
                self.navigation.visible = false;
                self.navigation.pick_goal = None;
                self.viewport.navigation_guides(Vec::new(), &[], None, None);
                self.start_safety()?;
                self.popup = Some(Popup::Safety {
                    index: self.safety_index,
                    preview: false,
                });
                self.highlight_finding(self.safety_index);
            }
            Action::Finding(forward) => self.navigate_finding(forward)?,
            Action::IgnoreFinding | Action::ClearFindingIgnore => {
                self.change_placement_ignore(action == Action::IgnoreFinding)?;
            }
            Action::IgnoredFindings => self.review_placement_ignores()?,
            Action::CancelSafety => {
                self.cancel_safety();
                self.status = "Cancelling Safety. The source is unchanged.".into();
            }
            Action::ChooseFix => {
                let index = self.safety_index;
                let finding = self
                    .safety_report
                    .as_ref()
                    .and_then(|r| r.findings.get(index))
                    .ok_or("Run Safety first")?;
                if finding.fix.is_none() || finding.placement_ignore.is_some() {
                    return Err("This issue has no eligible correction".into());
                }
                if !self.safety_choices.remove(&index) {
                    let _inserted = self.safety_choices.insert(index);
                }
                self.status = format!(
                    "{} corrections chosen. Preview group checks all conflicts before changing anything.",
                    self.safety_choices.len()
                );
            }
            Action::PreviewFix | Action::PreviewGroup => {
                self.preview_safety(action == Action::PreviewGroup)?;
            }
            Action::ApplyFix => self.apply_safety_preview()?,
            Action::CancelFix => {
                let Some(Popup::Safety { index, preview: _ }) = self.popup else {
                    return Err("Open Safety first".into());
                };
                self.restore_preview();
                self.popup = Some(Popup::Safety {
                    index,
                    preview: false,
                });
                self.highlight_finding(index);
                self.status = "Correction cancelled. No changes made.".into();
            }
            Action::InspectFinding => {
                let Some(Popup::Safety { index, preview: _ }) = self.popup else {
                    return Err("Open Safety first".into());
                };
                self.restore_preview();
                self.highlight_finding(index);
                self.popup = None;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn apply_safety_preview(&mut self) -> Result<(), String> {
        let Some(Popup::Safety {
            index,
            preview: true,
        }) = self.popup
        else {
            return Err("Preview this correction before applying it".into());
        };
        if !self.viewport.editing_scene_ready() {
            return Err("Wait for the correction preview to finish.".into());
        }
        let preview = self
            .safety_preview
            .take()
            .ok_or("Preview this correction first")?;
        let result = self
            .check_focused_edit(preview.candidate.raw())
            .and_then(|()| {
                self.document
                    .as_mut()
                    .ok_or("Open a project first")?
                    .commit_candidate(preview.candidate)
            });
        if let Err(error) = result {
            self.restore_preview();
            self.popup = Some(Popup::Safety {
                index,
                preview: false,
            });
            return Err(error);
        }
        self.popup = None;
        self.selected = self
            .document
            .as_ref()
            .and_then(crate::editor::Document::selection);
        self.changed();
        self.status = "Applied the reviewed corrections. Undo restores the previous map.".into();
        self.start_safety()
    }

    fn navigate_finding(&mut self, forward: bool) -> Result<(), String> {
        let Some(Popup::Safety { index, preview: _ }) = self.popup else {
            return Err("Open Safety first".into());
        };
        self.restore_preview();
        let count = self
            .safety_report
            .as_ref()
            .map_or(0, |report| report.findings.len());
        let active = |candidate: &usize| {
            self.safety_report
                .as_ref()
                .and_then(|report| report.findings.get(*candidate))
                .is_some_and(|finding| finding.placement_ignore.is_none())
        };
        let next = if forward {
            (index.saturating_add(1)..count).find(active)
        } else {
            (0..index).rev().find(active)
        }
        .unwrap_or(index);
        self.safety_index = next;
        self.popup = Some(Popup::Safety {
            index: next,
            preview: false,
        });
        self.highlight_finding(next);
        Ok(())
    }
    fn preview_safety(&mut self, group: bool) -> Result<(), String> {
        let Some(Popup::Safety { index, preview: _ }) = self.popup else {
            return Err("Open Safety first".into());
        };
        let document = self.document.as_ref().ok_or("Open a project first")?;
        let report = self.safety_report.as_ref().ok_or("Run Safety first")?;
        let (proposal, explanation) = if group {
            let findings = self
                .safety_choices
                .iter()
                .map(|i| {
                    report
                        .findings
                        .get(*i)
                        .ok_or("A chosen correction is stale. Run Safety again.")
                })
                .collect::<Result<Vec<_>, _>>()?;
            (
                safety::preview_group(document.raw(), &findings)?,
                format!(
                    "Previewing {} chosen compatible corrections. Apply commits them together in ONE undo step. Cancel preserves the exact original source. Reanalysis follows acceptance.",
                    findings.len()
                ),
            )
        } else {
            (
                self.fix_candidate(index)?,
                report
                    .findings
                    .get(index)
                    .and_then(|f| f.fix.as_ref())
                    .map_or_else(String::new, |f| f.explanation.clone()),
            )
        };
        self.check_focused_edit(&proposal)?;
        if &proposal == document.raw() {
            return Err("The selected correction would make no changes.".into());
        }
        let candidate = document.prepare_candidate(proposal)?;
        self.viewport.rebuild_draft(candidate.level());
        self.safety_preview = Some(safety::Preview {
            candidate,
            explanation,
        });
        self.popup = Some(Popup::Safety {
            index,
            preview: true,
        });
        self.status =
            "Correction preview only. Source and history unchanged; Apply creates one undo step."
                .into();
        Ok(())
    }
    fn change_placement_ignore(&mut self, ignore: bool) -> Result<(), String> {
        let Some(Popup::Safety { index, preview: _ }) = self.popup else {
            return Err("Open Safety first".into());
        };
        self.restore_preview();
        let finding = self
            .safety_report
            .as_ref()
            .and_then(|report| report.findings.get(index))
            .ok_or("Run Safety again to review the current placement")?;
        let document = self.document.as_mut().ok_or("Open a project first")?;
        if ignore {
            document.ignore_safety_finding(finding)?;
        } else {
            let key = finding
                .placement_ignore
                .as_ref()
                .ok_or("No saved ignore for this finding")?;
            document.clear_safety_ignore(&key.key)?;
        }
        self.changed();
        self.start_safety()?;
        self.popup = Some(Popup::Safety {
            index: 0,
            preview: false,
        });
        self.status = if ignore {
                    "Ignored only this warning and placement context. Save persists it; Undo restores it."
                } else {
                    "Cleared this placement ignore. Current warning and correction eligibility will be reviewed again."
                }.into();
        Ok(())
    }

    fn review_placement_ignores(&mut self) -> Result<(), String> {
        let report = self.safety_report.as_ref().ok_or("Run Safety first")?;
        let index = report
            .findings
            .iter()
            .enumerate()
            .skip(self.safety_index.saturating_add(1))
            .chain(
                report
                    .findings
                    .iter()
                    .enumerate()
                    .take(self.safety_index.saturating_add(1)),
            )
            .find_map(|(index, finding)| finding.placement_ignore.as_ref().map(|_| index))
            .ok_or("No saved placement ignores in this review")?;
        self.restore_preview();
        self.safety_index = index;
        self.popup = Some(Popup::Safety {
            index,
            preview: false,
        });
        self.highlight_finding(index);
        Ok(())
    }

    pub(in crate::editor) fn start_safety(&mut self) -> Result<(), String> {
        if self.safety_job.is_none() && self.safety_report.is_none() {
            let document = self.document.as_ref().ok_or("Open a project first")?;
            let revision = document.revision();
            let level = document.level().clone();
            let raw = Arc::new(document.raw().clone());
            self.safety_job = Some(safety::Job::start("safety", move |cancel| {
                Ok((revision, safety::review(&level, &raw, cancel)))
            })?);
            self.safety_index = 0;
            self.safety_choices.clear();
        }
        Ok(())
    }

    fn fix_candidate(&self, index: usize) -> Result<serde_json::Value, String> {
        let document = self.document.as_ref().ok_or("Open a project first")?;
        let finding = self
            .safety_report
            .as_ref()
            .and_then(|report| report.findings.get(index))
            .ok_or("Run Safety first")?;
        safety::preview_corrections(document.raw(), std::slice::from_ref(finding))
            .into_iter()
            .next()
            .ok_or("No conservative correction for this finding")?
    }

    pub(in crate::editor) fn poll_safety(&mut self) {
        let Some(result) = safety::Job::poll(&mut self.safety_job) else {
            return;
        };
        self.invalidate_chrome();
        let open = matches!(
            self.popup,
            Some(Popup::Safety {
                index: _,
                preview: _
            })
        );
        let (revision, report) = match result {
            Ok(Some(review)) => review,
            Ok(None) => {
                if open {
                    self.status = "Safety cancelled. Run checks to retry.".into();
                }
                return;
            }
            Err(error) => {
                self.status = format!("Safety stopped. {error}");
                return;
            }
        };
        if self
            .document
            .as_ref()
            .is_none_or(|doc| doc.revision() != revision)
        {
            if open {
                self.status = "The scene changed. Run checks again to review this revision.".into();
            }
            return;
        }
        let ignored = report
            .findings
            .iter()
            .filter(|finding| finding.placement_ignore.is_some())
            .count();
        let suppressed = report
            .findings
            .iter()
            .filter(|finding| {
                finding.placement_ignore.is_some() && finding.check != "saved-placement-ignore"
            })
            .count();
        self.status = format!(
            "Safety found {} active entries, {ignored} saved ignores and {} omitted details.",
            report.total_findings.saturating_sub(suppressed),
            report.omitted_findings
        );
        self.safety_report = Some(report);
        if open {
            self.highlight_finding(0);
        }
    }

    fn highlight_finding(&mut self, index: usize) {
        if let Some(finding) = self
            .safety_report
            .as_ref()
            .and_then(|report| report.findings.get(index))
        {
            if finding.category == safety::SafetyCategory::Review && finding.objects.is_empty() {
                self.viewport.highlight(None, &[]);
                return;
            }
            let visible = finding.objects.iter().copied().find(|id| {
                self.document
                    .as_ref()
                    .is_some_and(|doc| self.focus.included(doc.level(), *id))
            });
            if visible.is_none() && !finding.objects.is_empty() {
                self.viewport.highlight(None, &[]);
                self.status =
                    "This finding is hidden. Choose Layers > Show all to inspect it.".into();
                return;
            }
            self.selected = visible;
            self.viewport.select(self.selected);
            self.viewport
                .highlight(Some(finding.bounds), &finding.surfaces);
            self.viewport.frame_bounds(finding.bounds);
        }
    }

    pub(in crate::editor) fn cancel_safety(&self) {
        if let Some(job) = &self.safety_job {
            job.cancel();
        }
    }

    fn restore_preview(&mut self) {
        self.safety_preview = None;
        if matches!(
            self.popup,
            Some(Popup::Safety {
                index: _,
                preview: true
            })
        ) && let Some(document) = &self.document
        {
            self.viewport.rebuild(document.level());
        }
    }

    pub(in crate::editor) fn close_popup(&mut self) {
        if matches!(self.popup, Some(Popup::PropHunt(_))) {
            self.clear_prop_hunt_preview();
        }
        if matches!(self.popup, Some(Popup::TrimFinish { draft: _, page: _ })) {
            if let Some(Popup::TrimFinish { draft, page: _ }) = self.popup.take() {
                self.popup = Some(Popup::AuthoringForm(draft));
            }
            return;
        }
        if self.popup.is_none() {
            self.cancel_circuit_pick();
        }
        if matches!(
            self.popup,
            Some(Popup::Safety {
                index: _,
                preview: _
            })
        ) {
            self.cancel_safety();
        }
        self.preview_audio.clear_world();
        self.sound_preview_until = None;
        if matches!(self.popup, Some(Popup::AuthoringForm(_))) {
            self.discard_authoring_preview();
            self.status = "Cancelled. The map is unchanged.".into();
        }
        if matches!(self.popup, Some(Popup::Mount(_))) {
            self.status = "Mount cancelled. The original pose is unchanged.".into();
        }
        if matches!(self.popup, Some(Popup::Duct(_) | Popup::Stairs(_))) {
            self.status = "Cancelled. The map is unchanged.".into();
        }
        if let Some(Popup::Reuse(draft)) = &self.popup
            && draft.previewing()
        {
            self.status = "Preview cancelled. The map is unchanged.".into();
        }
        self.restore_preview();
        if matches!(
            self.popup,
            Some(
                Popup::Transform(_)
                    | Popup::Mount(_)
                    | Popup::Duct(_)
                    | Popup::Reuse(_)
                    | Popup::Stairs(_)
            )
        ) && let Some(document) = &self.document
        {
            self.viewport.rebuild(document.level());
        }
        self.popup = None;
    }
}
