#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

use freya::prelude::*;
mod chrome;
#[cfg(target_os = "windows")]
mod native_windows;
mod view;
use griffr_core::{GameTarget, LauncherEvent, UpdatePreview};
use griffr_gui::{
    catalog::DestinationError,
    client::{
        fixture_paths, Action, Client, InspectProgress, InspectionReporter, Local, LocalDisplay,
        Primary, Snapshot,
    },
    i18n::Text,
    library,
    presentation::{apply_progress, LaneView},
};
use griffr_runtime::{CatalogArtwork, LauncherMedia, MediaLocale};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
};
use view::app;

static CLIENT: OnceLock<Client> = OnceLock::new();
static ACTIVE_JOB: AtomicBool = AtomicBool::new(false);
static ACTIVE_INSPECT: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
fn cancel_inspection() {
    if let Some(token) = ACTIVE_INSPECT.lock().unwrap().take() {
        token.store(true, Ordering::Release);
    }
}
#[cfg(target_os = "windows")]
static MODAL_OPEN: AtomicBool = AtomicBool::new(false);
struct ActiveJobGuard;
impl Drop for ActiveJobGuard {
    fn drop(&mut self) {
        ACTIVE_JOB.store(false, Ordering::Release);
    }
}

fn main() {
    CLIENT.set(Client::from_args()).unwrap();
    let window = WindowConfig::new(app)
        .with_title("Griffr")
        .with_size(
            (1164. + chrome::SHADOW_LEFT + chrome::SHADOW_RIGHT).into(),
            (648. + chrome::SHADOW_TOP + chrome::SHADOW_BOTTOM).into(),
        )
        .with_decorations(false)
        .with_transparency(true)
        .with_background(Color::TRANSPARENT)
        .with_min_size(
            (820. + chrome::SHADOW_LEFT + chrome::SHADOW_RIGHT).into(),
            (620. + chrome::SHADOW_TOP + chrome::SHADOW_BOTTOM).into(),
        )
        .with_on_close(|_, _| {
            if ACTIVE_JOB.load(Ordering::Acquire) {
                CloseDecision::KeepOpen
            } else {
                cancel_inspection();
                CloseDecision::Close
            }
        });
    #[cfg(target_os = "windows")]
    let window = window.with_window_handle(native_windows::install);
    launch(LaunchConfig::new().with_window(window));
}
fn client() -> &'static Client {
    CLIENT.get().expect("client initialized")
}
fn fixture() -> bool {
    client().is_fixture()
}

#[derive(Clone)]
struct Confirmation {
    action: Action,
    plan: Option<UpdatePreview>,
}
#[derive(Clone)]
struct RemovedEntry {
    entry: library::Entry,
    index: usize,
    was_selected: bool,
    was_last_game: bool,
}
#[derive(Clone)]
enum InstallFailure {
    Destination(Text, Option<String>),
    Operation(String),
    Registration { path: PathBuf, detail: String },
    WorkerStopped,
}

impl From<DestinationError> for InstallFailure {
    fn from(error: DestinationError) -> Self {
        let (summary, detail) = match error {
            DestinationError::AbsolutePathRequired => (Text::AbsoluteFolderRequired, None),
            DestinationError::DedicatedFolderRequired => (Text::DedicatedFolderRequired, None),
            DestinationError::NotDirectory => (Text::InvalidGameFolder, None),
            DestinationError::RegisteredOverlap => (Text::RegisteredFolderOverlap, None),
            DestinationError::Io(error) => (Text::CannotReadGameFolder, Some(error.to_string())),
        };
        Self::Destination(summary, detail)
    }
}

#[derive(Clone, Default)]
struct Model {
    paths: Vec<PathBuf>,
    icons: HashMap<String, PathBuf>,
    /// Separate per-game catalog artwork (`get_game_image`), never populated from home `get_main_bg_image`.
    catalog_artwork: HashMap<String, CatalogArtwork>,
    /// Retained per-install home media (`get_main_bg_image`) to prevent flashing during inspection.
    home_media: HashMap<PathBuf, PathBuf>,
    previous_home_media: Option<PathBuf>,
    labels: HashMap<PathBuf, String>,
    selected: Option<PathBuf>,
    snapshot: Option<Snapshot>,
    snapshot_verified: bool,
    checking: bool,
    checking_local: Option<Local>,
    launch_checked: bool,
    update_checked: bool,
    inspection_generation: u64,
    busy: bool,
    running: Option<Action>,
    confirmation: Option<Confirmation>,
    lanes: Vec<LaneView>,
    latest_plan: Option<UpdatePreview>,
    integrity: Option<(usize, bool)>,
    error: Option<String>,
    feed: LauncherMedia,
    feed_key: Option<(PathBuf, GameTarget, MediaLocale)>,
    // An absent entry is awaiting inspection. None records an unreadable path.
    locals: HashMap<PathBuf, Option<Local>>,
    install_error: Option<InstallFailure>,
    registration_error: Option<String>,
    news_tab: usize,
    banner_index: usize,
    banner_revision: u64,
    log: Option<String>,
    preferences: library::Preferences,
    removed_entries: Vec<RemovedEntry>,
    preference_error: Option<String>,
}
fn install_title(local: &Local) -> String {
    if local.game.as_deref() == Some("endfield") {
        "Endfield".into()
    } else {
        local.title()
    }
}
fn install_label(local: &Local) -> String {
    format!("{} · {}", install_title(local), local.display_channel())
}
impl Model {
    fn accepts_inspection(&self, generation: u64) -> bool {
        self.inspection_generation == generation
    }
    fn snapshot_is_current(&self) -> bool {
        !self.checking
            && self.snapshot_verified
            && self
                .snapshot
                .as_ref()
                .is_some_and(|s| self.selected.as_ref() == Some(&s.local.path))
    }
    fn remember_preferences(&mut self) {
        if !fixture() {
            if let Some(path) = library::Preferences::location() {
                self.preference_error = self.preferences.save(&path).err();
            }
        }
    }
    fn forget_entry(&mut self, path: &std::path::Path) {
        if self.busy || !self.paths.iter().any(|p| p == path) {
            return;
        }
        let entry = library::Entry {
            path: path.to_owned(),
            label: self.labels.get(path).cloned(),
        };
        let removed = RemovedEntry {
            entry,
            index: self
                .paths
                .iter()
                .position(|p| p == path)
                .unwrap_or(self.paths.len()),
            was_selected: self.selected.as_deref() == Some(path),
            was_last_game: self.preferences.last_game.as_deref() == Some(path),
        };
        if !fixture() {
            if let Some(file) = library::location() {
                if let Err(e) = library::forget(&file, path) {
                    self.preference_error = Some(e);
                    return;
                }
            }
        }
        self.preference_error = None;
        self.paths.retain(|p| p != path);
        self.labels.remove(path);
        self.locals.remove(path);
        if self.selected.as_deref() == Some(path) {
            cancel_inspection();
            self.inspection_generation = self.inspection_generation.wrapping_add(1);
            self.checking = false;
            self.checking_local = None;
            self.selected = None;
            self.snapshot = None;
            self.feed = LauncherMedia::default();
            self.feed_key = None;
            self.news_tab = 0;
            self.banner_index = 0;
            self.banner_revision = self.banner_revision.wrapping_add(1);
            self.snapshot_verified = false;
            self.confirmation = None;
            self.error = None;
            self.lanes.clear();
            self.integrity = None;
            self.log = None;
            self.latest_plan = None;
        }
        if self.preferences.last_game.as_deref() == Some(path) {
            self.preferences.last_game = None;
            self.remember_preferences();
        }
        self.removed_entries.push(removed);
    }
    fn undo_forget(&mut self) -> Option<PathBuf> {
        if self.busy {
            return None;
        }
        let removed = self.removed_entries.last()?.clone();
        let entry = &removed.entry;
        if !fixture() {
            if let Some(file) = library::location() {
                if let Err(e) = library::restore_at(&file, entry, removed.index) {
                    self.preference_error = Some(e);
                    return None;
                }
            }
        }
        if !self.paths.contains(&entry.path) {
            self.paths
                .insert(removed.index.min(self.paths.len()), entry.path.clone());
        }
        if let Some(label) = &entry.label {
            self.labels.insert(entry.path.clone(), label.clone());
        }
        self.preference_error = None;
        if removed.was_last_game && self.preferences.last_game.is_none() {
            self.preferences.last_game = Some(entry.path.clone());
            self.remember_preferences();
        }
        self.removed_entries.pop();
        (removed.was_selected && self.selected.is_none()).then(|| entry.path.clone())
    }
    fn initial() -> Self {
        if fixture() {
            let paths: Vec<_> = fixture_paths().iter().map(PathBuf::from).collect();
            let labels = paths
                .iter()
                .filter_map(|p| {
                    let local = griffr_gui::client::fixture_local(p)?;
                    Some((p.clone(), install_label(&local)))
                })
                .collect();
            return Self {
                paths,
                labels,
                ..Self::default()
            };
        }
        let (preferences, preference_error) = library::Preferences::location()
            .map(|p| match library::Preferences::load(&p) {
                Ok(p) => (p, None),
                Err(e) => (library::Preferences::default(), Some(e)),
            })
            .unwrap_or_default();
        match library::location()
            .ok_or("No config directory".to_owned())
            .and_then(|p| library::read(&p))
        {
            Ok(entries) => Self {
                preferences,
                preference_error,
                paths: entries.iter().map(|e| e.path.clone()).collect(),
                labels: entries
                    .into_iter()
                    .filter_map(|e| e.label.map(|label| (e.path, label)))
                    .collect(),
                ..Self::default()
            },
            Err(e) => Self {
                preferences,
                preference_error,
                error: Some(e),
                ..Self::default()
            },
        }
    }
    fn remember_install(local: &Local) -> Result<(), String> {
        if fixture() {
            return Ok(());
        }
        let file = library::location().ok_or("No config directory")?;
        library::remember(
            &file,
            &library::Entry {
                path: local.path.clone(),
                label: Some(install_label(local)),
            },
        )
    }
    fn install_snapshot(&mut self, snapshot: Snapshot) {
        if let Err(error) = Self::remember_install(&snapshot.local) {
            self.error = Some(format!("Could not save game library: {error}"));
        }
        self.apply_snapshot(snapshot);
    }
    fn apply_snapshot(&mut self, s: Snapshot) {
        let path = s.local.path.clone();
        self.labels.insert(path.clone(), install_label(&s.local));
        self.locals.insert(path.clone(), Some(s.local.clone()));
        if !self.paths.contains(&path) {
            self.paths.push(path.clone());
        }
        self.removed_entries
            .retain(|removed| removed.entry.path != path);
        self.selected = Some(path);
        self.snapshot = Some(s);
        self.snapshot_verified = true;
        if self.preferences.last_game != self.selected {
            self.preferences.last_game = self.selected.clone();
            self.remember_preferences();
        }
    }
}
fn inspect(model: State<Model>, path: PathBuf) {
    inspect_installation(model, path, None);
}

fn register_installation(
    model: State<Model>,
    path: PathBuf,
    on_registered: impl FnOnce() + 'static,
) {
    inspect_installation(model, path, Some(Box::new(on_registered)));
}

fn inspect_installation(
    mut model: State<Model>,
    path: PathBuf,
    on_registered: Option<Box<dyn FnOnce()>>,
) {
    // `inspect` is called from side-effect callbacks; subscribing to `model`
    // here would make its own `model.write()` retrigger the effect in a loop.
    if model.peek().busy {
        return;
    }
    cancel_inspection();
    let token = Arc::new(AtomicBool::new(false));
    *ACTIVE_INSPECT.lock().unwrap() = Some(token.clone());
    let registering = on_registered.is_some();
    let generation = {
        let mut m = model.write();
        m.inspection_generation = m.inspection_generation.wrapping_add(1);
        m.checking = true;
        m.checking_local = None;
        m.launch_checked = false;
        m.update_checked = false;
        if registering {
            m.registration_error = None;
        } else {
            if m.selected.as_ref() != Some(&path) {
                if let Some(prev) = m
                    .selected
                    .as_ref()
                    .and_then(|old| m.home_media.get(old))
                    .cloned()
                {
                    m.previous_home_media = Some(prev);
                }
                m.feed = LauncherMedia::default();
                m.feed_key = None;
                m.news_tab = 0;
                m.banner_index = 0;
                m.banner_revision = m.banner_revision.wrapping_add(1);
            }
            m.snapshot_verified = false;
            m.error = None;
            m.log = None;
            m.selected = Some(path.clone());
            m.confirmation = None;
            m.latest_plan = None;
            m.lanes.clear();
            m.integrity = None;
        }
        m.inspection_generation
    };
    let (reporter, receiver) = InspectionReporter::channel();
    let source = client().clone();
    let inspection_path = path.clone();
    std::thread::spawn(move || {
        let result = source.inspect_progress(&inspection_path, &token, &reporter);
        reporter.complete(result);
    });
    spawn_in_window(async move {
        while let Ok(message) = receiver.recv().await {
            let mut m = model.write();
            if !m.accepts_inspection(generation) {
                return;
            }
            match message {
                InspectProgress::Local(local) => m.checking_local = Some(*local),
                InspectProgress::LaunchChecked => m.launch_checked = true,
                InspectProgress::UpdateChecked => m.update_checked = true,
                InspectProgress::Complete(result) => {
                    m.checking = false;
                    m.checking_local = None;
                    match result {
                        Ok(s) => {
                            if registering {
                                m.error = None;
                                m.log = None;
                                m.latest_plan = None;
                                m.lanes.clear();
                                m.integrity = None;
                            }
                            m.install_snapshot(*s);
                            drop(m);
                            if let Some(on_registered) = on_registered {
                                on_registered();
                            }
                        }
                        Err(error) if registering => m.registration_error = Some(error),
                        Err(error) => {
                            if m.paths.contains(&path) {
                                m.locals.insert(path.clone(), None);
                            }
                            m.feed = LauncherMedia::default();
                            m.feed_key = None;
                            m.error = Some(error);
                        }
                    }
                    return;
                }
            }
        }
        let mut m = model.write();
        if m.accepts_inspection(generation) {
            m.checking = false;
            m.checking_local = None;
            let error = "Inspection ended unexpectedly. Try again.".into();
            if registering {
                m.registration_error = Some(error);
            } else {
                m.error = Some(error);
            }
        }
    });
}

fn install_new(
    mut model: State<Model>,
    target: GameTarget,
    path: PathBuf,
    on_success: impl FnOnce() + 'static,
) {
    if model.peek().busy || fixture() {
        return;
    }
    let registered = model.peek().paths.clone();
    cancel_inspection();
    {
        let mut m = model.write();
        m.inspection_generation = m.inspection_generation.wrapping_add(1);
        m.checking = false;
        m.checking_local = None;
        m.busy = true;
        m.lanes.clear();
        m.install_error = None;
    }
    ACTIVE_JOB.store(true, Ordering::Release);
    let (sender, receiver) = async_channel::bounded(64);
    std::thread::spawn(move || {
        let _active = ActiveJobGuard;
        let result = (|| {
            let path = griffr_gui::catalog::destination(&path, &registered)?;
            client()
                .install_job(target.clone(), path.clone(), |event| {
                    let _ = sender.send_blocking(Ok(event));
                })
                .map_err(InstallFailure::Operation)?;
            let snapshot =
                client()
                    .inspect(&path)
                    .map_err(|detail| InstallFailure::Registration {
                        path: path.clone(),
                        detail,
                    })?;
            if snapshot.local.target().ok().as_ref() != Some(&target) {
                return Err(InstallFailure::Registration {
                    path,
                    detail: "Installed game or channel differs from the selected deployment."
                        .into(),
                });
            }
            Ok(snapshot)
        })();
        let _ = sender.send_blocking(Err(Box::new(result)));
    });
    spawn_in_window(async move {
        while let Ok(message) = receiver.recv().await {
            let mut m = model.write();
            match message {
                Ok(LauncherEvent::Progress { update }) => apply_progress(&mut m.lanes, update),
                Ok(_) => {}
                Err(result) => {
                    m.busy = false;
                    match *result {
                        Ok(snapshot) => match Model::remember_install(&snapshot.local) {
                            Ok(()) => {
                                m.error = None;
                                m.apply_snapshot(snapshot);
                                drop(m);
                                on_success();
                            }
                            Err(detail) => {
                                m.install_error = Some(InstallFailure::Registration {
                                    path: snapshot.local.path,
                                    detail,
                                });
                            }
                        },
                        Err(error) => m.install_error = Some(error),
                    }
                    return;
                }
            }
        }
        let mut m = model.write();
        m.busy = false;
        m.install_error = Some(InstallFailure::WorkerStopped);
    });
}
fn ask_operation(mut model: State<Model>, action: Action) {
    let mut m = model.write();
    if m.busy || !m.snapshot_is_current() {
        return;
    }
    m.confirmation = Some(Confirmation { action, plan: None });
}
enum JobMessage {
    Event(LauncherEvent),
    Complete {
        result: Result<String, String>,
        refreshed: Option<Result<Box<Snapshot>, String>>,
    },
}
fn perform(mut model: State<Model>, action: Action) {
    let snapshot = {
        let m = model.read();
        if m.busy || !m.snapshot_is_current() {
            return;
        }
        let Some(s) = &m.snapshot else {
            return;
        };
        if action == Action::Launch && s.primary() != Primary::Launch {
            return;
        }
        if action.modifies_install() && m.confirmation.as_ref().map(|c| c.action) != Some(action) {
            return;
        }
        s.clone()
    };
    {
        let mut m = model.write();
        m.busy = true;
        m.running = Some(action);
        m.confirmation = None;
        m.log = None;
        m.error = None;
        m.latest_plan = None;
        m.lanes.clear();
        m.integrity = None;
    }
    ACTIVE_JOB.store(true, Ordering::Release);
    let (sender, receiver) = async_channel::bounded(64);
    let source = client().clone();
    std::thread::spawn(move || {
        let active = ActiveJobGuard;
        let result = source.execute_job(action, &snapshot, |event| {
            let _ = sender.send_blocking(JobMessage::Event(event));
        });
        // On success or failure of mutation, re-read persisted reality before permitting any new launch.
        let refreshed = action
            .modifies_install()
            .then(|| source.inspect(&snapshot.local.path).map(Box::new));
        drop(active);
        let _ = sender.send_blocking(JobMessage::Complete { result, refreshed });
    });
    spawn_in_window(async move {
        while let Ok(message) = receiver.recv().await {
            let mut m = model.write();
            match message {
                JobMessage::Event(LauncherEvent::Progress { update }) => {
                    apply_progress(&mut m.lanes, update)
                }
                JobMessage::Event(LauncherEvent::UpdatePlan { plan }) => m.latest_plan = Some(plan),
                JobMessage::Event(LauncherEvent::Verification { issues, repaired }) => {
                    m.integrity = Some((issues, repaired))
                }
                JobMessage::Complete { result, refreshed } => {
                    m.busy = false;
                    m.running = None;
                    match result {
                        Ok(log) => {
                            m.log = Some(if log.trim().is_empty() {
                                "Command completed.".into()
                            } else {
                                log
                            });
                            if action == Action::UpdatePreview {
                                if let Some(plan) = m.latest_plan.clone() {
                                    m.confirmation = Some(Confirmation {
                                        action: Action::Update,
                                        plan: Some(plan),
                                    });
                                } else {
                                    m.error=Some("No typed update plan returned. Refresh or inspect command details; no changes made.".into());
                                }
                            }
                        }
                        Err(e) => m.error = Some(e),
                    }
                    if let Some(refreshed) = refreshed {
                        match refreshed {
                            Ok(s) => m.install_snapshot(*s),
                            Err(e) => {
                                // Keep the underlying artwork but invalidate action authority.
                                m.snapshot_verified = false;
                                m.error = Some(match m.error.take() {
                                    Some(operation) => {
                                        format!("{operation}; Refresh after operation failed: {e}")
                                    }
                                    None => format!("Refresh after operation failed: {e}"),
                                });
                            }
                        }
                    }
                    return;
                }
            }
        }
        let mut m = model.write();
        m.busy = false;
        m.running = None;
        m.snapshot_verified = false;
        m.error = Some("Launcher worker ended unexpectedly. Refresh before acting.".into());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use griffr_gui::client::Local;

    #[test]
    fn retained_artwork_does_not_authorize_stale_installation() {
        let path = PathBuf::from("game");
        let s = Snapshot {
            local: Local {
                path: path.clone(),
                backend: "hypergryph".into(),
                region: None,
                channel: None,
                sub_channel: None,
                version: Some("1".into()),
                game: None,
            },
            update: Err("offline".into()),
            preflight: Ok(()),
            launch_state: None,
        };
        let mut model = Model {
            snapshot: Some(s),
            selected: Some(path.clone()),
            snapshot_verified: true,
            ..Model::default()
        };
        assert!(model.snapshot_is_current());
        model.checking = true;
        assert!(!model.snapshot_is_current());
        assert!(
            !model.busy,
            "background check must not lock launcher navigation"
        );
        model.inspection_generation = 2;
        assert!(
            !model.accepts_inspection(1),
            "superseded result must not become action authority"
        );
        assert!(model.accepts_inspection(2));
        model.checking = false;
        model.snapshot_verified = false;
        assert!(!model.snapshot_is_current());
        model.snapshot_verified = true;
        model.selected = Some(PathBuf::from("other-game"));
        assert!(!model.snapshot_is_current());
        assert!(model.snapshot.is_some());
    }
}
