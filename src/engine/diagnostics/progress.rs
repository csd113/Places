//! Optional preparation feedback shared by engine workers and tool front ends.
//!
//! Workers publish stages and atomic counts through an installed observer.
//! Presentation, signal handling and application completion policy belong to
//! that observer; the engine has no dependency on a compiler or native UI.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

static ACTIVE: Mutex<Option<Arc<dyn Reporter>>> = Mutex::new(None);
static ENABLED: AtomicBool = AtomicBool::new(false);

/// A front end's adapter for preparation feedback and cancellation.
pub(crate) trait Reporter: Send + Sync {
    fn stage(&self, label: &str, unit: &'static str);
    fn current_work(&self, total: usize) -> Option<Arc<Counter>>;
    fn start_work(&self, label: &str, total: usize, unit: &'static str) -> Option<Arc<Counter>>;
    fn refresh(&self);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn submissions(&self) -> Option<Arc<Submissions>> {
        None
    }
    fn cancellation_flag(&self) -> Arc<AtomicBool>;
}

/// Keeps one observer installed until its front end stops the session.
pub(crate) struct Subscription;

/// Installs the sole active preparation observer.
pub(crate) fn subscribe(reporter: Arc<dyn Reporter>) -> Result<Subscription, String> {
    let mut active = ACTIVE.lock().map_err(|error| error.to_string())?;
    if active.is_some() {
        return Err("a preparation progress observer is already active".into());
    }
    *active = Some(reporter);
    drop(active);
    ENABLED.store(true, Ordering::Relaxed);
    Ok(Subscription)
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE.lock() {
            ENABLED.store(false, Ordering::Relaxed);
            *active = None;
        }
    }
}

fn active() -> Option<Arc<dyn Reporter>> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    ACTIVE.lock().ok()?.as_ref().map(Arc::clone)
}

pub(crate) fn cancellation_flag() -> Arc<AtomicBool> {
    active().map_or_else(
        || {
            crate::engine::resources::current().map_or_else(
                || Arc::new(AtomicBool::new(false)),
                |budget| Arc::clone(&budget.cancelled),
            )
        },
        |reporter| reporter.cancellation_flag(),
    )
}

pub(crate) fn check_cancelled() -> Result<(), String> {
    crate::engine::resources::checkpoint()?;
    if active().is_some_and(|reporter| reporter.cancellation_flag().load(Ordering::Relaxed)) {
        Err("build interrupted".into())
    } else {
        Ok(())
    }
}

pub(crate) fn stage(label: impl AsRef<str>) {
    stage_with_unit(label.as_ref(), "receivers");
}

pub(crate) fn stage_with_unit(label: &str, unit: &'static str) {
    if let Some(reporter) = active() {
        reporter.stage(label, unit);
    }
}

/// The dispatch type is independent of the stage being prepared on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum BakeStep {
    Direct,
    Reflected,
    Filter,
    Water,
    ProbeActivation,
    ProbeTrace,
}

/// Positions belong to submitted rows. Only validated probe phases supply
/// explicit room indices. Surface membership is resolved by the observer.
pub(crate) struct Batch {
    pub step: BakeStep,
    pub points: Vec<([f32; 3], Option<usize>)>,
}

#[derive(Default)]
pub(crate) struct Submissions(Mutex<Vec<std::sync::Weak<Batch>>>);

impl Submissions {
    pub(crate) fn snapshot(&self) -> Vec<Arc<Batch>> {
        self.0.lock().map_or_else(
            |_| Vec::new(),
            |batches| {
                batches
                    .iter()
                    .filter_map(std::sync::Weak::upgrade)
                    .collect()
            },
        )
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(crate) fn submit(&self, data: Batch) -> Arc<Batch> {
        let batch = Arc::new(data);
        if let Ok(mut batches) = self.0.lock() {
            batches.retain(|entry| entry.strong_count() > 0);
            batches.push(Arc::downgrade(&batch));
        }
        batch
    }
}

/// Hold the returned ticket until the existing wait or readback. Dropping it
/// on error or cancellation also removes the dispatch from future snapshots.
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[must_use]
pub(crate) fn submitted(
    step: BakeStep,
    points: impl Iterator<Item = ([f32; 3], Option<usize>)>,
) -> Option<Arc<Batch>> {
    let submissions = active()?.submissions()?;
    Some(submissions.submit(Batch {
        step,
        points: points.collect(),
    }))
}

/// Completed items in one pass; the observer owns the human-readable view.
pub(crate) struct Counter {
    pub(crate) done: AtomicUsize,
    pub(crate) total: usize,
    pub(crate) unit: &'static str,
}

/// Acquired once per parallel pass; updates are a relaxed atomic per batch.
pub(crate) struct Work(pub(crate) Option<Arc<Counter>>);

impl Work {
    pub(crate) fn current(total: usize) -> Self {
        Self(active().and_then(|reporter| reporter.current_work(total)))
    }

    pub(crate) fn start(label: &str, total: usize, unit: &'static str) -> Self {
        Self(active().and_then(|reporter| reporter.start_work(label, total, unit)))
    }

    pub(crate) fn advance(&self, count: usize) {
        if let Some(counter) = &self.0 {
            let _previous = counter.done.fetch_add(count, Ordering::Relaxed);
        }
    }

    pub(crate) fn finish(&self) {
        if self.0.is_some()
            && let Some(reporter) = active()
        {
            reporter.refresh();
        }
    }
}
