//! Opt-in editor telemetry. Only the event pump resolves locations and writes
//! records. Workers never wait for a pipe or for a room lookup.
use crate::engine::{
    level::{LevelDef, RoomDef},
    progress::{BakeStep, Submissions},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io::Write as _, sync::Arc};

pub const ENV: &str = "PLACES_EDITOR_BAKE_ACTIVITY";
pub const PREFIX: &str = "[places-bake-activity-v1] ";
const POINT_LIMIT: usize = 128;
const ROOM_LIMIT: usize = 64;

pub(super) struct Source {
    level: String,
    hash: String,
    rooms: Vec<RoomDef>,
    pub submissions: Arc<Submissions>,
}

impl Source {
    pub fn new(level: &LevelDef, hash: &str) -> Self {
        Self {
            level: level.id.clone(),
            hash: hash.into(),
            rooms: level.rooms.clone(),
            submissions: Arc::default(),
        }
    }
}

/// Only one containing volume is evidence. Shared boundaries and stacked
/// floors must not be attributed by nearest distance or by array order.
pub(super) fn unique_room(rooms: &[RoomDef], [x, y, z]: [f32; 3]) -> Option<usize> {
    let mut candidates = rooms.iter().enumerate().filter(|(_, r)| {
        x >= r.x
            && x <= r.x + r.width
            && z >= r.z
            && z <= r.z + r.depth
            && y >= r.floor_y
            && y <= r.ceiling_y_at(x, z)
    });
    candidates
        .next()
        .map(|(i, _)| i)
        .filter(|_| candidates.next().is_none())
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Activity {
    pub level: String,
    pub hash: String,
    pub source: String,
    pub variant: String,
    pub stage: String,
    pub elapsed_millis: u64,
    pub step: BakeStep,
    pub rooms: Vec<usize>,
    pub points: Vec<[f32; 3]>,
    pub mixed: bool,
    pub partial: bool,
}

impl Activity {
    pub(crate) fn matches(&self, p: &super::events::Progress) -> bool {
        self.elapsed_millis == p.elapsed_millis
            && self.source == p.source
            && self.variant == p.variant
            && self.stage == p.stage
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let value: Self = serde_json::from_slice(bytes).ok()?;
        (value.hash.len() == 64
            && value.hash.bytes().all(|c| c.is_ascii_hexdigit())
            && !value.level.is_empty()
            && value.level.len() <= 256
            && value.rooms.len() <= ROOM_LIMIT
            && value.rooms.is_sorted()
            && value.rooms.iter().all(|&i| {
                u64::try_from(i).is_ok_and(|n| n < crate::engine::level::MAX_LEVEL_ROOMS)
            })
            && value.points.len() <= POINT_LIMIT
            && value
                .points
                .iter()
                .flatten()
                .all(|v| v.is_finite() && v.abs() <= 1.0e6))
        .then_some(value)
    }

    pub(super) fn sample(source: &Source, progress: &super::events::Progress) -> Option<Self> {
        let batches = source.submissions.snapshot();
        let step = batches.first()?.step;
        let mut rooms = BTreeSet::new();
        let mut points = Vec::new();
        let mut mixed = false;
        let mut partial = false;
        // Budget worst-case overlap on adversarial 8,000-room levels. Spread
        // the budget across every outstanding dispatch, never just the last.
        let budget = 4_000_000_usize.checked_div(batches.len())?;
        let markers = POINT_LIMIT.checked_div(batches.len())?;
        for batch in &batches {
            if step != batch.step {
                return None;
            }
            let samples = if matches!(step, BakeStep::ProbeActivation | BakeStep::ProbeTrace) {
                batch.points.len()
            } else {
                budget.checked_div(source.rooms.len()).unwrap_or(budget)
            };
            let stride = batch.points.len().div_ceil(samples.max(1)).max(1);
            partial |= stride > 1;
            let spacing = batch.points.len().div_ceil(markers.max(1)).max(1);
            for (i, &(position, known)) in batch.points.iter().enumerate().step_by(stride) {
                if let Some(room) = known.or_else(|| unique_room(&source.rooms, position)) {
                    let _added = rooms.insert(room);
                } else {
                    mixed = true;
                }
                if i.is_multiple_of(spacing) && points.len() < POINT_LIMIT {
                    points.push(position);
                }
            }
        }
        Some(Self {
            level: source.level.clone(),
            hash: source.hash.clone(),
            source: progress.source.clone(),
            variant: progress.variant.clone(),
            stage: progress.stage.clone(),
            elapsed_millis: progress.elapsed_millis,
            step,
            partial: partial || rooms.len() > ROOM_LIMIT,
            rooms: rooms.into_iter().take(ROOM_LIMIT).collect(),
            points,
            mixed,
        })
    }
}

pub(super) fn emit(source: &Source, progress: &super::events::Progress) {
    if let Some(activity) = Activity::sample(source, progress)
        && let Ok(record) = serde_json::to_string(&activity)
        && record.len() < 15 * 1024
    {
        let _written = writeln!(std::io::stderr().lock(), "{PREFIX}{record}");
    }
}
