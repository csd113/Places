//! SDL input stays on the frame loop. One bounded worker owns Explore scans,
//! visible card submissions and installation. Browsing cannot supersede a write.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use sdl3::dialog::DialogError;

use super::{AppState, FrameLoop, loading::Worker};
use crate::engine::loader::{self, LevelManager};
use crate::game::multiplayer::{PlayerName, lobby::Lobby};

type Selection = Result<Vec<PathBuf>, DialogError>;

struct Report {
    message: String,
    archive: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct View {
    selected: usize,
    rows: Vec<usize>,
}

enum Task {
    Lobby(Vec<usize>, PlayerName),
    Refresh,
    Cards(View),
    Install(Option<PathBuf>),
}

enum Response {
    Lobby(Lobby),
    Catalog(Box<LevelManager>, Option<Result<Report, String>>),
    Cards(View, loader::MenuCards),
}

fn install(owner: &mut LevelManager, source: Option<PathBuf>) -> Result<Report, String> {
    let Some(path) = source else {
        let counts = owner.import_available()?;
        let message = if counts.installed_or_updated == 0 && counts.unchanged == 0 {
            "No packages found in the import folders.".to_string()
        } else {
            counts.to_string()
        };
        return Ok(Report {
            message,
            archive: false,
        });
    };
    let archive = loader::is_map_zip(&path);
    let message = if archive {
        owner.import_zip(&path)?.to_string()
    } else {
        let installed = owner.import_file(&path)?;
        format!("{} - {}", installed.entry.name, installed.outcome.label())
    };
    Ok(Report { message, archive })
}

#[derive(Default)]
pub(super) struct MapImport {
    dialog: Option<Receiver<Selection>>,
    worker: Option<Worker<Task, Response>>,
    running: bool,
    refreshing: bool,
    deferred: Option<loader::LevelEntry>,
    requested: Option<View>,
    checking_lobby: bool,
    displayed: Option<(View, loader::MenuCards)>,
}

impl MapImport {
    pub(super) const fn busy(&self) -> bool {
        self.dialog.is_some() || self.running
    }

    pub(super) fn shutdown(&mut self) {
        if let Some(worker) = &mut self.worker {
            worker.shutdown();
        }
        self.dialog = None;
    }

    pub(super) fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(Worker::is_finished)
    }

    pub(super) fn join_finished(&mut self) -> Result<(), String> {
        if let Some(worker) = &mut self.worker {
            let _joined = worker.join_finished()?;
        }
        Ok(())
    }

    fn submit(&mut self, task: Task, manager: &LevelManager) -> Result<(), String> {
        if self.worker.is_none() {
            let mut owner = manager.fork_for_loading();
            self.worker = Some(Worker::spawn(move |request: Task, control| {
                let _budget = control.enter_budget();
                let report = match request {
                    Task::Lobby(rows, host) => {
                        return Lobby::prepare(&owner, &rows, host)
                            .map(Response::Lobby)
                            .map(Some);
                    }
                    Task::Cards(view) => {
                        let cards = owner.menu_cards(view.selected, &view.rows);
                        return Ok(Some(Response::Cards(view, cards)));
                    }
                    Task::Refresh => {
                        owner.refresh_checked()?;
                        None
                    }
                    Task::Install(path) => Some(install(&mut owner, path)),
                };
                Ok(Some(Response::Catalog(
                    Box::new(owner.fork_for_loading()),
                    report,
                )))
            })?);
        }
        let worker = self.worker.as_mut().ok_or("Missing catalog worker")?;
        let checking = matches!(task, Task::Lobby(_, _));
        let installing = matches!(task, Task::Install(_));
        let refreshing = matches!(task, Task::Refresh);
        let _request = worker.request(task)?;
        self.running = installing;
        self.checking_lobby = checking;
        self.refreshing = refreshing;
        self.displayed = None;
        self.requested = None;
        self.deferred = None;
        Ok(())
    }

    pub(super) fn prepare_lobby(
        &mut self,
        manager: &LevelManager,
        rows: Vec<usize>,
        host: PlayerName,
    ) -> Result<(), String> {
        if self.refreshing || self.busy() || self.checking_lobby {
            return Err("Wait until the map list is ready.".into());
        }
        self.submit(Task::Lobby(rows, host), manager)
    }

    pub(super) const fn refreshing(&self) -> bool {
        self.refreshing
    }

    pub(super) fn cards(
        &mut self,
        manager: &LevelManager,
        selected: usize,
        rows: Vec<usize>,
    ) -> Option<&loader::MenuCards> {
        if self.busy() || self.refreshing || self.checking_lobby {
            return None;
        }
        let view = View { selected, rows };
        if self
            .displayed
            .as_ref()
            .is_none_or(|(shown, cards)| *shown != view || !cards.current())
            && self.requested.as_ref() != Some(&view)
        {
            match self.submit(Task::Cards(view.clone()), manager) {
                Ok(()) => self.requested = Some(view),
                Err(problem) => crate::engine::logging::warn_once("explore-cards", problem),
            }
            return None;
        }
        self.displayed.as_ref().map(|(_, cards)| cards)
    }

    pub(super) fn defer_selection(&mut self, entry: &loader::LevelEntry) -> bool {
        if self.refreshing {
            self.deferred = Some(entry.clone());
        }
        self.refreshing
    }

    pub(super) fn leave(&mut self) {
        self.deferred = None;
        self.displayed = None;
        if (self.requested.take().is_some() || std::mem::take(&mut self.checking_lobby))
            && let Some(worker) = &mut self.worker
        {
            worker.cancel();
        }
    }

    fn selection(&mut self) -> Option<Result<Option<PathBuf>, String>> {
        let selection = match self.dialog.as_ref()?.try_recv() {
            Ok(Ok(paths)) => Ok(paths.into_iter().next()),
            Ok(Err(DialogError::Canceled)) => Ok(None),
            Ok(Err(error)) => Err(error.to_string()),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("The file picker stopped unexpectedly".into()),
        };
        self.dialog = None;
        Some(selection)
    }
}

impl FrameLoop<'_> {
    pub(super) fn refresh_explore(&mut self) {
        if !self.map_import.busy() {
            self.trace
                .record("explore_refresh", self.load_generation, "");
            if let Err(error) = self.map_import.submit(Task::Refresh, self.level_manager) {
                self.ui_state.set_status(error, true);
            }
        }
    }

    pub(super) fn import_levels(&mut self) {
        if self.map_import.busy() {
            return;
        }
        match self
            .map_import
            .submit(Task::Install(None), self.level_manager)
        {
            Ok(()) => self.ui_state.set_status("Importing packages...", false),
            Err(error) => self
                .ui_state
                .set_status(format!("Import failed: {error}"), true),
        }
    }

    pub(super) fn choose_import_file(&mut self) {
        if self.map_import.busy() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let result = sdl3::dialog::show_open_file_dialog(
            &[sdl3::dialog::DialogFileFilter {
                name: "Compiled map or map ZIP",
                pattern: "placesmap;zip",
            }],
            None::<&std::path::Path>,
            false,
            &*self.window,
            Box::new(move |selection, _filter| {
                let _sent = sender.send(selection);
            }),
        );
        match result {
            Ok(()) => self.map_import.dialog = Some(receiver),
            Err(error) => self
                .ui_state
                .set_status(format!("Could not open import file picker: {error}"), true),
        }
    }

    pub(super) fn poll_map_import(&mut self) {
        if let Some(selection) = self.map_import.selection() {
            let started = selection.and_then(|path| {
                path.map(|selected| {
                    self.map_import
                        .submit(Task::Install(Some(selected)), self.level_manager)
                })
                .transpose()
            });
            match started {
                Ok(Some(())) => self
                    .ui_state
                    .set_status("Importing selected file...", false),
                Ok(None) => {}
                Err(error) => self
                    .ui_state
                    .set_status(format!("Import failed: {error}"), true),
            }
        }
        let Some((_, outcome)) = self.map_import.worker.as_mut().and_then(Worker::poll) else {
            return;
        };
        self.map_import.running = false;
        self.map_import.refreshing = false;
        self.map_import.requested = None;
        if std::mem::take(&mut self.map_import.checking_lobby)
            && let Some(crate::game::ui::LobbyView::Picking {
                checking,
                count: _,
                selected: _,
            }) = &mut self.ui_state.local_games.lobby
        {
            *checking = false;
        }
        match outcome {
            Ok(Response::Lobby(room)) => self.open_lobby(room),
            Ok(Response::Cards(view, cards)) => {
                if (self.game.app_state() == AppState::LevelSelect
                    || self.ui_state.local_games.lobby.is_some())
                    && cards.current()
                {
                    self.trace.record("explore_cards", self.load_generation, "");
                    self.map_import.displayed = Some((view, cards));
                }
            }
            Ok(Response::Catalog(manager, report)) => {
                self.trace
                    .record("explore_catalog", self.load_generation, "");
                let selected = self.ui_state.level_select_idx;
                let deferred = self.map_import.deferred.take().filter(|entry| {
                    self.game.app_state() == AppState::LevelSelect
                        && self.load_intent.is_none()
                        && self.level_manager.get_menu_entry(selected) == Some(entry)
                });
                *self.level_manager = *manager;
                self.refresh_level_entries();
                self.ui_state.pointer.invalidate();
                if let Some(result) = report {
                    match result {
                        Ok(status) if status.archive => {
                            self.ui_state.set_import_report(status.message);
                        }
                        Ok(status) => self.ui_state.set_status(status.message, false),
                        Err(error) => self
                            .ui_state
                            .set_status(format!("Import failed: {error}"), true),
                    }
                } else if let Some(entry) = deferred {
                    // A scan can reorder or retire entries. Never activate
                    // the new occupant of a user's previous row.
                    if self.level_manager.get_menu_entry(selected) == Some(&entry) {
                        self.offer_checkpoint(entry);
                    } else {
                        self.ui_state
                            .set_status("Installed levels changed. Select the level again.", true);
                    }
                }
            }
            Err(error) => {
                self.map_import.deferred = None;
                self.ui_state.set_status(error, true);
            }
        }
    }
}
