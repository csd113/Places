//! Three pixel buffers circulate between the CPU decoder and the render
//! thread. Only the decoder waits, on an empty pool, until a buffer returns.

use super::{
    Job,
    decode::{Movie, Sample},
};
use crate::engine::{logging, render::Renderer};
use std::sync::{
    atomic::Ordering,
    mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
};
use std::time::{Duration, Instant};

const BUFFERS: usize = 3;
const LOAD_LIMIT: Duration = Duration::from_secs(3);
const STALL_LIMIT: Duration = Duration::from_millis(300);

pub(super) struct Playback {
    worker: Job<()>,
    ready: Receiver<Sample>,
    recycle: SyncSender<Vec<u8>>,
    pending: Option<Sample>,
    started: Instant,
    due: Option<Instant>,
    shown_loop: u64,
}

impl Playback {
    pub(super) fn start(now: Instant) -> Result<Self, String> {
        let (recycle, free) = mpsc::sync_channel(BUFFERS);
        for _ in 0..BUFFERS {
            recycle
                .try_send(Vec::new())
                .map_err(|error| error.to_string())?;
        }
        let (output, ready) = mpsc::sync_channel(BUFFERS);
        let worker = Job::start("places-menu-movie", move |cancelled| {
            let mut movie = Movie::open(cancelled)?;
            while let Ok(pixels) = free.recv() {
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                let next = movie.next(pixels)?;
                match output.try_send(next) {
                    Ok(()) => {}
                    Err(TrySendError::Disconnected(_)) => break,
                    Err(TrySendError::Full(_)) => return Err("movie frame queue overflow".into()),
                }
            }
            Ok(())
        })?;
        Ok(Self {
            worker,
            ready,
            recycle,
            pending: None,
            started: now,
            due: None,
            shown_loop: 0,
        })
    }

    pub(super) const fn displayed(&self) -> bool {
        self.due.is_some()
    }

    pub(super) fn cancel(self) -> Job<()> {
        self.worker.cancel();
        logging::info("[menu] movie stopped");
        // Dropping the recycle sender wakes a decoder sleeping on free.recv().
        self.worker
    }

    fn receive(&self) -> Result<Option<Sample>, String> {
        match self.ready.try_recv() {
            Ok(sample) => Ok(Some(sample)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err("movie stopped delivering frames".into()),
        }
    }

    fn recycle(&self, pixels: Vec<u8>) -> Result<(), String> {
        self.recycle
            .try_send(pixels)
            .map_err(|error| error.to_string())
    }

    /// Start with two ready frames. Thereafter follow the encoded timestamps,
    /// dropping overdue samples instead of uploading a burst after a slow turn.
    pub(super) fn advance(&mut self, renderer: &mut Renderer, now: Instant) -> Result<(), String> {
        let mut due = self.due.unwrap_or(now);
        if now < due {
            return Ok(());
        }
        let late = now.saturating_duration_since(due) > STALL_LIMIT;
        let loading_expired =
            !self.displayed() && now.saturating_duration_since(self.started) > LOAD_LIMIT;
        if self.pending.is_none() {
            self.pending = self.receive()?;
        }
        let Some(mut sample) = self.pending.take() else {
            if late || loading_expired {
                return Err("movie playback stalled".into());
            }
            return Ok(());
        };
        if late {
            // The decoder delivered a frame. A slow event pump, e.g. a window
            // move or native capture, must not disable playback permanently.
            due = now;
        } else if self.displayed() {
            for _ in 1..BUFFERS {
                let after = sample.deadline(due)?;
                if after > now {
                    break;
                }
                let Some(newer) = self.receive()? else {
                    break;
                };
                self.recycle(sample.frame.rgba)?;
                sample = newer;
                due = after;
            }
        } else {
            let Some(second) = self.receive()? else {
                if loading_expired {
                    return Err("movie playback stalled".into());
                }
                self.pending = Some(sample);
                return Ok(());
            };
            self.pending = Some(second);
        }
        let next = sample.deadline(due)?;
        sample.frame.upload(renderer)?;
        if !self.displayed() {
            logging::info(format_args!(
                "[menu] first movie frame {}x{} after {} ms",
                sample.frame.width,
                sample.frame.height,
                now.saturating_duration_since(self.started).as_millis()
            ));
        } else if sample.cycle != self.shown_loop {
            logging::info(format_args!("[menu] movie loop {}", sample.cycle));
        }
        self.due = Some(next);
        self.shown_loop = sample.cycle;
        self.recycle(sample.frame.rgba)
    }
}
