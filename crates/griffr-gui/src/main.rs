#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

use freya::prelude::*;
mod chrome;
#[cfg(target_os = "windows")]
mod native_windows;
mod view;
use griffr_core::{LauncherEvent, UpdatePreview};
use griffr_gui::{
    client::{fixture_paths, Action, Client, Primary, Snapshot},
    library,
    presentation::{apply_progress, LaneView},
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
};
use view::app;

static CLIENT: OnceLock<Client> = OnceLock::new();
static ACTIVE_JOB: AtomicBool = AtomicBool::new(false);

fn main() {
    CLIENT
        .set(Client::from_args().expect("Locate sibling CLI"))
        .unwrap();
    let window = WindowConfig::new(app)
        .with_title("Griffr")
        .with_size(1164., 648.)
        .with_decorations(false)
        .with_min_size(820., 620.)
        .with_on_close(|_, _| {
            if ACTIVE_JOB.load(Ordering::Acquire) {
                CloseDecision::KeepOpen
            } else {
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
#[derive(Clone, Default)]
struct Model {
    paths: Vec<PathBuf>,
    media: HashMap<PathBuf, PathBuf>,
    previous_media: Option<PathBuf>,
    icons: HashMap<String, PathBuf>,
    media_checked: HashSet<PathBuf>,
    labels: HashMap<PathBuf, String>,
    last_by_game: HashMap<String, PathBuf>,
    selected: Option<PathBuf>,
    snapshot: Option<Snapshot>,
    snapshot_verified: bool,
    busy: bool,
    running: Option<Action>,
    confirmation: Option<Confirmation>,
    lanes: Vec<LaneView>,
    latest_plan: Option<UpdatePreview>,
    integrity: Option<(usize, bool)>,
    error: Option<String>,
    log: Option<String>,
    preferences: library::Preferences,
    removed_entry: Option<library::Entry>,
    preference_error: Option<String>,
}
impl Model {
    fn snapshot_is_current(&self) -> bool {
        self.snapshot_verified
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
        self.last_by_game.retain(|_, p| p != path);
        if self.selected.as_deref() == Some(path) {
            self.previous_media = self.media.get(path).cloned();
            self.selected = None;
            self.snapshot = None;
            self.snapshot_verified = false;
        }
        if self.preferences.last_game.as_deref() == Some(path) {
            self.preferences.last_game = None;
            self.remember_preferences();
        }
        self.removed_entry = Some(entry);
    }
    fn undo_forget(&mut self) {
        let Some(entry) = self.removed_entry.clone() else {
            return;
        };
        if !fixture() {
            if let Some(file) = library::location() {
                if let Err(e) = library::remember(&file, &entry) {
                    self.preference_error = Some(e);
                    return;
                }
            }
        }
        if !self.paths.contains(&entry.path) {
            self.paths.push(entry.path.clone());
        }
        if let Some(label) = entry.label {
            self.labels.insert(entry.path, label);
        }
        self.removed_entry = None;
        self.preference_error = None;
    }
    fn initial() -> Self {
        if fixture() {
            let paths: Vec<_> = fixture_paths().iter().map(PathBuf::from).collect();
            let labels = paths
                .iter()
                .map(|p| {
                    let name = p.file_name().unwrap().to_string_lossy();
                    let label = match name.as_ref() {
                        "arknights-ready" => "Arknights · Ready",
                        "endfield-update" => "Endfield · Update",
                        "arknights-blocked" => "Arknights · Recovery",
                        _ => "Endfield · Offline",
                    };
                    (p.clone(), label.to_owned())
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
                error: Some(e),
                ..Self::default()
            },
        }
    }
    fn install_snapshot(&mut self, s: Snapshot) {
        let path = s.local.path.clone();
        let title = if s.local.known_game.as_deref() == Some("endfield") {
            "Endfield".into()
        } else {
            s.local.title()
        };
        let context = if fixture() {
            match s.primary() {
                Primary::Launch if s.update.is_err() => "Offline".to_owned(),
                Primary::Launch => "Ready".to_owned(),
                Primary::PreviewUpdate => "Update".to_owned(),
                Primary::ResumePatch | Primary::ResumeUpdate | Primary::ResumeRepair => {
                    "Recovery".to_owned()
                }
                _ => "Blocked".to_owned(),
            }
        } else {
            s.local.display_channel()
        };
        let label = format!("{title} · {context}");
        self.labels.insert(path.clone(), label.clone());
        self.last_by_game.insert(title.clone(), path.clone());
        if !fixture() {
            if let Some(p) = library::location() {
                if let Err(e) = library::remember(
                    &p,
                    &library::Entry {
                        path: path.clone(),
                        label: Some(label),
                    },
                ) {
                    self.error = Some(format!("Could not save game library: {e}"));
                }
            }
        }
        if !self.paths.contains(&path) {
            self.paths.push(path.clone());
        }
        self.selected = Some(path);
        self.snapshot = Some(s);
        self.snapshot_verified = true;
        if self.preferences.last_game != self.selected {
            self.preferences.last_game = self.selected.clone();
            self.remember_preferences();
        }
    }
}
fn inspect(mut model: State<Model>, path: PathBuf) {
    if model.read().busy {
        return;
    }
    {
        let mut m = model.write();
        m.busy = true;
        if let Some(image) = m
            .snapshot
            .as_ref()
            .and_then(|s| m.media.get(&s.local.path))
            .cloned()
        {
            m.previous_media = Some(image);
        }
        // Retain the last verified snapshot for visual continuity. The requested
        // path is independent and gates all actions until inspection succeeds.
        m.snapshot_verified = false;
        m.error = None;
        m.log = None;
        m.selected = Some(path.clone());
        m.confirmation = None;
        m.latest_plan = None;
        m.lanes.clear();
        m.integrity = None;
    }
    let (sender, receiver) = async_channel::bounded(1);
    let (media_sender, media_receiver) = async_channel::bounded(1);
    let source = client().clone();
    std::thread::spawn(move || {
        let result = source.inspect(&path);
        let local = result.as_ref().ok().map(|s| s.local.clone());
        let _ = sender.send_blocking(result);
        if let Some(local) = local {
            let image = source.background(&local);
            let _ = media_sender.send_blocking((local.path, image));
        }
    });
    spawn_in_window(async move {
        let result = receiver
            .recv()
            .await
            .map_err(|e| e.to_string())
            .and_then(|x| x);
        let mut m = model.write();
        m.busy = false;
        match result {
            Ok(s) => m.install_snapshot(s),
            Err(e) => m.error = Some(e),
        }
    });
    spawn_in_window(async move {
        if let Ok((path, image)) = media_receiver.recv().await {
            let mut m = model.write();
            m.media_checked.insert(path.clone());
            if let Some(image) = image {
                m.media.insert(path, image);
            }
        }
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
        let result = source.execute_job(action, &snapshot, |event| {
            let _ = sender.send_blocking(JobMessage::Event(event));
        });
        // On success or failure of mutation, re-read persisted reality before permitting any new launch.
        let refreshed = action
            .modifies_install()
            .then(|| source.inspect(&snapshot.local.path).map(Box::new));
        ACTIVE_JOB.store(false, Ordering::Release);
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
                                m.error = Some(format!("Refresh after operation failed: {e}"));
                            }
                        }
                    }
                    break;
                }
            }
        }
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
                known_game: None,
                known_region: None,
                known_channel: None,
                known_sub_channel: None,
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
        model.snapshot_verified = false;
        assert!(!model.snapshot_is_current());
        model.snapshot_verified = true;
        model.selected = Some(PathBuf::from("other-game"));
        assert!(!model.snapshot_is_current());
        assert!(model.snapshot.is_some());
    }
}
