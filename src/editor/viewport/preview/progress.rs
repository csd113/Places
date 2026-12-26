//! Progress and cooperative cancellation for the private Test Map snapshot.
use crate::engine::progress::{Counter, Reporter};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub(in crate::editor) struct Progress {
    state: Mutex<(String, Option<Arc<Counter>>)>,
    cancel: Arc<AtomicBool>,
}
impl Progress {
    pub fn new(cancel: Arc<AtomicBool>) -> Self {
        Self {
            state: Mutex::new(("Preparing full scene geometry".into(), None)),
            cancel,
        }
    }
    pub fn label(&self) -> String {
        self.state.lock().map_or_else(
            |_| "Preparing preview".into(),
            |state| {
                state.1.as_ref().map_or_else(
                    || state.0.clone(),
                    |work| {
                        format!(
                            "{} / {}/{} {}",
                            state.0,
                            work.done.load(Ordering::Relaxed).min(work.total),
                            work.total,
                            work.unit
                        )
                    },
                )
            },
        )
    }
}
impl Reporter for Progress {
    fn stage(&self, label: &str) {
        if let Ok(mut state) = self.state.lock() {
            *state = (label.into(), None);
        }
    }
    fn start_work(&self, label: &str, total: usize, unit: &'static str) -> Option<Arc<Counter>> {
        let work = Arc::new(Counter {
            done: std::sync::atomic::AtomicUsize::new(0),
            total,
            unit,
        });
        if let Ok(mut state) = self.state.lock() {
            *state = (label.into(), Some(Arc::clone(&work)));
        }
        Some(work)
    }
    fn refresh(&self) {}
    fn cancellation_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }
}
