//! Image-only front end. The event loop owns every upload. Each worker has
//! its own channels so invalidating a run also revokes all pending frames.

mod decode;
mod playback;

use crate::engine::{logging, render::Renderer};
use decode::Frame;
use playback::Playback;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::Instant;

struct Job<T> {
    cancelled: Arc<AtomicBool>,
    handle: JoinHandle<Result<T, String>>,
}

impl<T: Send + 'static> Job<T> {
    fn start(
        name: &str,
        task: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
    ) -> Result<Self, String> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let token = Arc::clone(&cancelled);
        let handle = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || task(&token))
            .map_err(|error| error.to_string())?;
        Ok(Self { cancelled, handle })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    fn finished(&self) -> bool {
        self.handle.is_finished()
    }

    fn finish(self) -> Result<T, String> {
        self.handle.join().map_err(|payload| {
            format!(
                "menu media worker stopped unexpectedly: {}",
                logging::panic_message(payload.as_ref())
            )
        })?
    }
}

#[derive(Default)]
enum Poster {
    #[default]
    Dormant,
    Loading(Job<Frame>),
    Ready(Frame),
    Unavailable,
}

impl Poster {
    fn load() -> Self {
        match Job::start("places-menu-poster", decode::poster) {
            Ok(job) => Self::Loading(job),
            Err(error) => {
                logging::info(format_args!("[menu] poster unavailable: {error}"));
                Self::Unavailable
            }
        }
    }

    fn poll(&mut self, renderer: &mut Renderer) {
        if matches!(self, Self::Dormant) {
            *self = Self::load();
        }
        if matches!(self, Self::Loading(job) if job.finished())
            && let Self::Loading(job) = std::mem::replace(self, Self::Unavailable)
        {
            match job.finish() {
                Ok(frame) => {
                    *self = Self::Ready(frame);
                    self.restore(renderer);
                }
                Err(error) => logging::info(format_args!("[menu] poster unavailable: {error}")),
            }
        }
    }

    fn restore(&self, renderer: &mut Renderer) {
        if let Self::Ready(frame) = self {
            match frame.upload(renderer) {
                Ok(()) => {
                    logging::info(format_args!(
                        "[menu] poster {}x{}",
                        frame.width, frame.height
                    ));
                    return;
                }
                Err(error) => logging::info(format_args!("[menu] poster upload failed: {error}")),
            }
        }
        renderer.clear_menu_frame();
    }
}

#[derive(Default)]
pub(in crate::game) struct MenuBackground {
    poster: Poster,
    playback: Option<Playback>,
    retiring: Option<Job<()>>,
    attempted: bool,
}

impl MenuBackground {
    /// Decode the static frame alongside startup, before a renderer is needed.
    /// Movie work starts only after the event loop admits the menu and preset.
    pub(in crate::game) fn preload_poster() -> Self {
        Self {
            poster: Poster::load(),
            playback: None,
            retiring: None,
            attempted: false,
        }
    }

    pub(in crate::game) fn update(
        &mut self,
        renderer: &mut Renderer,
        animated: bool,
        now: Instant,
    ) {
        if self.retiring.as_ref().is_some_and(Job::finished) {
            self.join_movie();
        }
        self.poster.poll(renderer);
        if !animated {
            self.attempted = false;
            self.retire(renderer);
            return;
        }
        if self.retiring.is_some() || matches!(self.poster, Poster::Loading(_)) {
            return;
        }
        if !self.attempted {
            self.attempted = true;
            match Playback::start(now) {
                Ok(player) => self.playback = Some(player),
                Err(error) => logging::info(format_args!("[menu] movie unavailable: {error}")),
            }
        }
        if let Some(player) = &mut self.playback
            && let Err(error) = player.advance(renderer, now)
        {
            logging::info(format_args!("[menu] movie fallback: {error}"));
            self.retire(renderer);
        }
    }

    /// On a preset change the current worker loses its routes to the UI
    /// immediately. A replacement waits for retirement without blocking input.
    fn retire(&mut self, renderer: &mut Renderer) {
        if let Some(player) = self.playback.take() {
            let displayed = player.displayed();
            self.retiring = Some(player.cancel());
            if displayed {
                self.poster.restore(renderer);
            }
        }
    }

    fn join_movie(&mut self) {
        if let Some(worker) = self.retiring.take()
            && let Err(error) = worker.finish()
        {
            logging::info(format_args!("[menu] movie decoder: {error}"));
        }
    }

    fn shutdown(&mut self) {
        if let Some(player) = self.playback.take() {
            self.retiring = Some(player.cancel());
        }
        if let Poster::Loading(loader) = std::mem::take(&mut self.poster) {
            loader.cancel();
            drop(loader.finish());
        }
        self.join_movie();
        self.attempted = false;
    }

    pub(in crate::game) fn stop(&mut self, renderer: &mut Renderer) {
        renderer.clear_menu_frame();
        self.shutdown();
    }
}

impl Drop for MenuBackground {
    fn drop(&mut self) {
        self.shutdown();
    }
}
