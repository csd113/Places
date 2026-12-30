//! Safety and navigation each own one cancellable inspection of an immutable
//! document snapshot. Joining the worker is the sole result handoff.
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};

pub(in crate::editor) struct Worker<T> {
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<T, String>>>,
}

impl<T: Send + 'static> Worker<T> {
    pub(in crate::editor) fn start(
        name: &'static str,
        inspect: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
    ) -> Result<Self, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let token = Arc::clone(&cancel);
        let worker = thread::Builder::new()
            .name(format!("places-editor-{name}"))
            .spawn(move || {
                // Asset decoding and navigation workers inherit this job's
                // cancellation, independently of preview, play and publication.
                let budget = crate::engine::resources::DecodeBudget::new(Arc::clone(&token));
                let _scope = crate::engine::resources::enter(Some(budget));
                crate::engine::resources::checkpoint()?;
                inspect(&token)
            })
            .map_err(|error| format!("Cannot start {name} analysis: {error}"))?;
        Ok(Self {
            cancel,
            worker: Some(worker),
        })
    }
}

impl<T> Worker<T> {
    pub(in crate::editor) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub(in crate::editor) fn cancelling(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Only a finished worker can be taken from the host. A stop requested
    /// during its final step still discards that step's output.
    pub(in crate::editor) fn poll(slot: &mut Option<Self>) -> Option<Result<Option<T>, String>> {
        if !slot.as_ref()?.worker.as_ref()?.is_finished() {
            return None;
        }
        let mut job = slot.take()?;
        let result = job.worker.take()?.join();
        Some(if job.cancelling() {
            Ok(None)
        } else {
            result
                .unwrap_or_else(|_| Err("The inspection worker stopped unexpectedly.".into()))
                .map(Some)
        })
    }
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.cancel();
            let _finished = worker.join();
        }
    }
}
