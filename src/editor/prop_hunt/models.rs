//! Only real model instances enter the picker. Use the same checks as the
//! loader without opening a GLB or touching the disk on the editor thread.
use super::{App, Filter, Popup, Section, rules};
use crate::engine::{level::LevelDef, prop_hunt, render::UiImage};
use std::{collections::BTreeMap, sync::Arc};

pub(in crate::editor) const PAGE_SIZE: usize = 4;

#[derive(Default)]
pub(in crate::editor) struct Row {
    pub id: String,
    pub name: String,
    pub allowed: bool,
    pub usable: usize,
    pub placed: usize,
    reasons: BTreeMap<String, usize>,
    searchable: String,
}

impl Row {
    fn rejected(&mut self, reason: String) {
        let count = self.reasons.entry(reason).or_default();
        *count = count.saturating_add(1);
    }

    pub(in crate::editor) fn reason(&self) -> Option<&str> {
        self.reasons.keys().next().map(String::as_str)
    }

    fn visible(&self, filter: Filter, query: &str) -> bool {
        let include = match filter {
            Filter::Eligible => self.usable != 0,
            Filter::Allowed => self.allowed,
            Filter::All => self.placed != 0 || self.allowed,
        };
        include && self.searchable.contains(query)
    }
}

pub(in crate::editor) struct Models {
    pub rows: Vec<Row>,
    pub filter: Filter,
    pub query: String,
    pub page: usize,
    pub eligible: usize,
    pub visible: Vec<usize>,
    detail: Option<(usize, usize)>,
    pub(super) measured: bool,
}

impl Models {
    fn collect(app: &App, level: &LevelDef) -> Vec<Row> {
        let mut models = BTreeMap::<&str, Row>::new();
        for prop in &level.props {
            let entry = models.entry(&prop.model).or_default();
            entry.placed = entry.placed.saturating_add(1);
            let result = prop_hunt::model_path(&app.catalog, prop).and_then(|path| {
                let asset = app.viewport.resident_model(path).ok_or_else(|| {
                    if app.viewport.document_scene_ready() {
                        "Model is hidden or unavailable. Show all objects and refresh.".to_owned()
                    } else {
                        "Wait for the scene preview, then refresh.".to_owned()
                    }
                })?;
                prop_hunt::measure(prop, &asset)
            });
            match result {
                Ok(_) => entry.usable = entry.usable.saturating_add(1),
                Err(reason) => entry.rejected(reason),
            }
        }
        if let Some(settings) = rules(level) {
            for id in &settings.models {
                let _entry = models.entry(id).or_default();
            }
        }
        models
            .into_iter()
            .map(|(id, mut row)| {
                row.id = id.to_owned();
                row.name = app
                    .catalog
                    .get(id)
                    .map_or_else(|| id.into(), |asset| asset.display_name.clone());
                if row.placed == 0 {
                    row.rejected(
                        "No instance in this level. Place it or remove it from Allowed.".into(),
                    );
                }
                row.searchable = format!("{id} {}", row.name).to_lowercase();
                row
            })
            .collect()
    }

    pub(super) fn new(app: &App, level: &LevelDef) -> Self {
        let mut models = Self {
            rows: Vec::new(),
            filter: Filter::Eligible,
            query: String::new(),
            page: 0,
            eligible: 0,
            visible: Vec::new(),
            detail: None,
            measured: false,
        };
        // New drafts have no declared model to verify until the picker opens.
        // Reuse the measured rows across all subsequent rule and pose edits.
        if rules(level).is_some_and(|settings| !settings.models.is_empty()) {
            models.refresh(app, level);
        }
        models
    }

    pub(super) fn refresh(&mut self, app: &App, level: &LevelDef) {
        self.rows = Self::collect(app, level);
        self.measured = app.viewport.document_scene_ready();
        self.eligible = self.rows.iter().filter(|row| row.usable > 0).count();
        self.update(level);
    }

    pub(super) fn update(&mut self, level: &LevelDef) {
        for row in &mut self.rows {
            row.allowed =
                rules(level).is_some_and(|settings| settings.models.binary_search(&row.id).is_ok());
        }
        self.filter();
    }

    pub(super) fn filter(&mut self) {
        let query = self.query.trim().to_lowercase();
        self.detail = None;
        self.visible.clear();
        self.visible.extend(
            self.rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| row.visible(self.filter, &query).then_some(index)),
        );
        self.page = self.page.min(self.pages().saturating_sub(1));
    }

    pub(in crate::editor) const fn pages(&self) -> usize {
        self.visible.len().div_ceil(PAGE_SIZE)
    }

    pub(in crate::editor) fn shown(&self) -> impl Iterator<Item = (usize, &Row)> {
        self.visible
            .iter()
            .skip(self.page.saturating_mul(PAGE_SIZE))
            .take(PAGE_SIZE)
            .filter_map(|&index| Some((index, self.rows.get(index)?)))
    }

    pub(super) fn current(&self, index: usize) -> Result<&Row, String> {
        self.shown()
            .find(|(i, _)| *i == index)
            .map(|(_, row)| row)
            .ok_or_else(|| "Choose a model from the current page.".into())
    }

    pub(super) fn inspect(&mut self, index: usize) -> Result<(), String> {
        let row = self.current(index)?;
        let offset = self
            .detail
            .filter(|(previous, _)| *previous == index)
            .and_then(|(_, position)| position.saturating_add(1).checked_rem(row.reasons.len()))
            .unwrap_or_default();
        self.detail = Some((index, offset));
        Ok(())
    }

    pub(in crate::editor) fn detail(&self) -> Option<String> {
        let (index, offset) = self.detail?;
        let row = self.rows.get(index)?;
        Some(row.reasons.iter().nth(offset).map_or_else(
            || {
                format!(
                    "{} - all {} placed instances are eligible.",
                    row.id, row.placed
                )
            },
            |(reason, count)| {
                format!(
                    "{} - {count} rejected. {reason} ({}/{}, press Details to cycle)",
                    row.id,
                    offset.saturating_add(1),
                    row.reasons.len()
                )
            },
        ))
    }

    pub(super) fn problem(&self) -> Option<String> {
        let row = self
            .rows
            .iter()
            .find(|row| row.allowed && row.usable == 0)?;
        Some(format!(
            "{} has no eligible placement. {}",
            row.id,
            row.reason()?
        ))
    }
}

impl App {
    pub(in crate::editor) fn prop_hunt_images(&mut self) -> Vec<UiImage> {
        let Some(Popup::PropHunt(panel)) = &self.popup else {
            return Vec::new();
        };
        let ids = if panel.section == Section::Models {
            panel
                .models
                .shown()
                .map(|(_, row)| row.id.clone())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if self.browser.request_page(&ids, 0, PAGE_SIZE) {
            self.invalidate_chrome();
        }
        ids.iter()
            .enumerate()
            .filter_map(|(index, id)| {
                Some(UiImage {
                    bounds: self
                        .viewport
                        .layout()
                        .rect(crate::editor::ui::prop_hunt::image_rect(index), true),
                    image: Arc::clone(self.browser.image(id)?),
                })
            })
            .collect()
    }
}
