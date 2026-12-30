//! Optional preparation feedback shared by engine workers and tool front ends.
//!
//! Workers publish stages and atomic counts through an installed observer.
//! Presentation, signal handling and application completion policy belong to
//! that observer; the engine has no dependency on a compiler or native UI.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

thread_local! {
    static CURRENT: RefCell<Option<Arc<dyn Reporter>>> = const { RefCell::new(None) };
}

/// A front end's adapter for preparation feedback and cancellation.
pub(crate) trait Reporter: Send + Sync {
    fn stage(&self, label: &str);
    fn start_work(&self, label: &str, total: usize, unit: &'static str) -> Option<Arc<Counter>>;
    fn refresh(&self);
    fn cancellation_flag(&self) -> Arc<AtomicBool>;
    fn worker_limit(&self) -> Option<usize> {
        None
    }
    /// A checkpoint is returning a cancellation error to its caller.
    fn cancellation_observed(&self) {}
    /// A failed or cancelled operation had to leave temporary work behind.
    fn cleanup_incomplete(&self) {}
}

/// A binding belongs to its current thread. Workers inherit only the observer,
/// never a guard capable of clearing their parent's binding.
pub(crate) struct Subscription(PhantomData<Rc<()>>);

/// Installs a job's observer on its worker, isolated from other jobs.
pub(crate) fn subscribe(reporter: Arc<dyn Reporter>) -> Result<Subscription, String> {
    CURRENT.with_borrow_mut(|current| {
        if current.is_some() {
            return Err("a preparation observer is already bound to this worker".into());
        }
        *current = Some(reporter);
        Ok(Subscription(PhantomData))
    })
}

impl Drop for Subscription {
    fn drop(&mut self) {
        drop(CURRENT.take());
    }
}

pub(crate) fn active() -> Option<Arc<dyn Reporter>> {
    CURRENT.with_borrow(Clone::clone)
}

pub(crate) fn cancellation_observed() {
    if let Some(reporter) = active() {
        reporter.cancellation_observed();
    }
}

pub(crate) fn cleanup_incomplete() {
    if let Some(reporter) = active() {
        reporter.cleanup_incomplete();
    }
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
    if let Some(reporter) = active()
        && reporter.cancellation_flag().load(Ordering::Relaxed)
    {
        reporter.cancellation_observed();
        Err("build interrupted".into())
    } else {
        Ok(())
    }
}

pub(crate) fn stage(label: impl AsRef<str>) {
    if let Some(reporter) = active() {
        reporter.stage(label.as_ref());
    }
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
