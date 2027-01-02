//! Single ordered publication stream. The bound includes queued snapshots,
//! the active write and results that the owner has not yet acknowledged.
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::JoinHandle;

use super::{Installation, Location, Publication, Published, Stored, WriteOutcome};
use crate::game::persistence::checkpoint::Captured;

const CAPACITY: usize = 4;

pub(super) enum Job {
    Collection(Publication),
    Checkpoint {
        generation: u64,
        name: String,
        save: Box<Captured>,
    },
}

pub(super) enum Reply {
    Collection {
        requested: (u64, usize),
        resetting: bool,
        result: Result<Published, String>,
    },
    Checkpoint {
        generation: u64,
        name: String,
        result: Result<WriteOutcome, String>,
    },
}

impl Job {
    fn execute(self, location: &Location) -> Reply {
        match self {
            Self::Collection(publication) => Reply::Collection {
                requested: (
                    publication.progress.generation(),
                    publication.progress.count(),
                ),
                resetting: publication.progress.reset_pending(),
                result: publication.publish(location),
            },
            Self::Checkpoint {
                generation,
                name,
                save,
            } => Reply::Checkpoint {
                generation,
                result: checkpoint(location, &name, &save),
                name,
            },
        }
    }
}

fn checkpoint(location: &Location, name: &str, save: &Captured) -> Result<WriteOutcome, String> {
    let _work = crate::engine::perf::workload::span("checkpoint_publish", 1);
    let receipt = location
        .try_lock()?
        .ok_or("Collection save is busy. Retry the checkpoint.")?;
    let Stored::Valid(progress, _) = receipt.read() else {
        return Err("Collection save is unavailable. Repair it or clear progress before saving a checkpoint.".into());
    };
    if progress.generation() != save.snapshot.campaign_generation {
        return Err(
            "Collection progress changed. Re-enter this level before saving a checkpoint.".into(),
        );
    }
    save.publish(name, &receipt)
}

struct Thread {
    jobs: SyncSender<(Location, Job)>,
    replies: Receiver<Reply>,
    handle: JoinHandle<()>,
}

impl Thread {
    fn start() -> Result<Self, String> {
        let (jobs, work) = mpsc::sync_channel::<(Location, Job)>(CAPACITY);
        let (done, replies) = mpsc::sync_channel(CAPACITY);
        let handle = std::thread::Builder::new()
            .name("places-saves".into())
            .spawn(move || {
                let mut sequence = 0_u64;
                for (location, job) in work {
                    let reply = job.execute(&location);
                    sequence = sequence.saturating_add(1);
                    crate::engine::perf::workload::report("save", sequence);
                    if done.send(reply).is_err() {
                        break;
                    }
                }
            })
            .map_err(|problem| format!("Cannot start save writer: {problem}"))?;
        Ok(Self {
            jobs,
            replies,
            handle,
        })
    }
}

#[derive(Default)]
pub(super) struct Writer {
    thread: Option<Thread>,
    owners: VecDeque<Installation>,
}

impl Writer {
    pub const fn idle(&self) -> bool {
        self.owners.is_empty()
    }

    pub const fn full(&self) -> bool {
        self.owners.len() >= CAPACITY
    }

    pub fn pending(&self, owner: &Installation) -> bool {
        self.owners.iter().any(|item| item.same_owner(owner))
    }

    pub fn submit(&mut self, location: &Location, job: Job) -> Result<(), String> {
        if self.full() {
            return Err("Save queue is full. Try again shortly.".into());
        }
        if self.thread.is_none() {
            self.thread = Some(Thread::start()?);
        }
        let thread = self.thread.as_ref().ok_or("Save writer unavailable")?;
        thread
            .jobs
            .try_send((location.clone(), job))
            .map_err(|problem| format!("Save writer unavailable: {problem}"))?;
        self.owners.push_back(location.installation.clone());
        Ok(())
    }

    pub fn poll(&mut self) -> Result<Option<(Installation, Reply)>, String> {
        if self.idle() {
            return Ok(None);
        }
        let thread = self.thread.as_ref().ok_or("Save writer unavailable")?;
        let reply = match thread.replies.try_recv() {
            Ok(reply) => reply,
            Err(mpsc::TryRecvError::Empty) => return Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.owners.clear();
                return Err("Save writer stopped before confirming pending saves".into());
            }
        };
        let owner = self.owners.pop_front().ok_or("No owner for save reply")?;
        Ok(Some((owner, reply)))
    }

    pub fn finish(&mut self) -> Result<(), String> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        drop(thread.jobs);
        thread
            .handle
            .join()
            .map_err(|_panic| "Save writer stopped unexpectedly".to_string())
    }
}
