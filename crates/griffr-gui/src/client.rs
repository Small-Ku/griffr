//! In-process launcher client backed directly by `griffr-runtime` and provider APIs.
use griffr_core::{LaunchRecovery, LaunchState, LauncherEvent};
pub use griffr_runtime::LocalInstallInfo as Local;
#[cfg(feature = "fixture")]
use std::time::Instant;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub trait LocalDisplay {
    fn title(&self) -> String;
    fn display_channel(&self) -> String;
    fn identity(&self) -> String;
}
impl LocalDisplay for Local {
    fn title(&self) -> String {
        match self.game.as_deref() {
            Some("arknights") => "Arknights".into(),
            Some("endfield") => "Arknights: Endfield".into(),
            Some(s) => s.to_owned(),
            None => "Unknown game".into(),
        }
    }
    /// Compact, truthful region/provider label for the launcher chrome.
    fn display_channel(&self) -> String {
        use griffr_core::ChannelId;
        let region = match self.region.as_deref() {
            Some("cn") => "CN",
            Some("sg") => "Global",
            Some("en") => "EN",
            Some("jp") => "JP",
            Some("kr") => "KR",
            Some(x) => x,
            None => "?",
        };
        let channel = self.channel.as_deref();
        let sub = self.sub_channel.as_deref();
        let provider = if self.backend == "yostar" {
            "YoStar"
        } else if sub == Some(ChannelId::EPIC.as_str()) {
            "Epic"
        } else if sub == Some(ChannelId::GOOGLE_PLAY.as_str()) {
            "Google Play"
        } else if channel == Some(ChannelId::BILIBILI.as_str()) {
            "Bilibili"
        } else if (channel == Some(ChannelId::CN_OFFICIAL.as_str())
            || channel == Some(ChannelId::SG_OFFICIAL.as_str()))
            && (sub.is_none() || sub == channel)
        {
            "Official"
        } else {
            return format!(
                "{region} · {}/{}",
                channel.unwrap_or("?"),
                sub.unwrap_or("?")
            );
        };
        format!("{region} · {provider}")
    }
    fn identity(&self) -> String {
        use griffr_core::ChannelId;
        let region_id = self.region.as_deref().unwrap_or("unknown");
        let region = match region_id {
            "cn" => "China",
            "sg" => "Global",
            "jp" => "Japan",
            "kr" => "Korea",
            "en" => "Global (YoStar)",
            other => other,
        };
        let channel = self.channel.as_deref();
        let sub_channel = self.sub_channel.as_deref();
        match channel {
            Some(id) if id == ChannelId::BILIBILI.as_str() => {
                format!("{region} / Bilibili ({id}/{})", sub_channel.unwrap_or("?"))
            }
            Some(id)
                if id == ChannelId::CN_OFFICIAL.as_str()
                    || id == ChannelId::SG_OFFICIAL.as_str() =>
            {
                format!("{region} / Official ({id}/{})", sub_channel.unwrap_or("?"))
            }
            Some(id) => format!("{region} / channel {id}/{}", sub_channel.unwrap_or("?")),
            None => format!("{region} / {}", self.backend),
        }
    }
}
#[derive(Debug, Clone)]
pub struct Remote {
    pub version: String,
}

#[derive(Debug, Clone)]
pub enum InspectProgress {
    Local(Box<Local>),
    LaunchChecked,
    UpdateChecked,
    Complete(Result<Box<Snapshot>, String>),
}
#[cfg(feature = "gui")]
pub struct InspectionReporter(async_channel::Sender<InspectProgress>);
#[cfg(feature = "gui")]
impl InspectionReporter {
    pub fn channel() -> (Self, async_channel::Receiver<InspectProgress>) {
        let (sender, receiver) = async_channel::unbounded();
        (Self(sender), receiver)
    }
    fn send(&self, event: InspectProgress) {
        let _ = self.0.send_blocking(event);
    }
    pub fn complete(&self, result: Result<Snapshot, String>) {
        self.send(InspectProgress::Complete(result.map(Box::new)));
    }
}
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub local: Local,
    pub update: Result<Remote, String>,
    pub preflight: Result<(), String>,
    pub launch_state: Option<LaunchState>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Primary {
    Launch,
    PreviewUpdate,
    ResumePatch,
    ResumeUpdate,
    ResumeRepair,
    Blocked,
    Retry,
}
impl Snapshot {
    pub fn primary(&self) -> Primary {
        if let Some(state) = &self.launch_state {
            match state.recovery {
                LaunchRecovery::ResumePatch => return Primary::ResumePatch,
                LaunchRecovery::ResumeUpdate => return Primary::ResumeUpdate,
                LaunchRecovery::ResumeRepair => return Primary::ResumeRepair,
                LaunchRecovery::NeedsAttention => return Primary::Blocked,
                LaunchRecovery::None => {}
            }
        }
        if self.preflight.is_err() {
            return Primary::Blocked;
        }
        if self.local.version.is_none() {
            return Primary::Retry;
        }
        match &self.update {
            Ok(remote) if Some(remote.version.as_str()) != self.local.version.as_deref() => {
                Primary::PreviewUpdate
            }
            _ => Primary::Launch, // a failed remote query does not invalidate a locally launchable install
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Launch,
    LaunchPreflight,
    UpdatePreview,
    VerifyPreview,
    Update,
    Recover,
    Verify,
    Repair,
}
impl Action {
    pub fn modifies_install(self) -> bool {
        matches!(self, Self::Update | Self::Recover | Self::Repair)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Launch => "Start game",
            Self::LaunchPreflight => "Launch preflight",
            Self::UpdatePreview => "Preview update",
            Self::VerifyPreview => "Preview integrity check",
            Self::Update => "Apply update",
            Self::Recover => "Resume patch",
            Self::Verify => "Verify files",
            Self::Repair => "Repair files",
        }
    }
}

fn runtime_block_on<F: std::future::Future>(fut: F) -> Result<F::Output, String> {
    let rt = compio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    Ok(rt.block_on(fut))
}

fn block_on<T>(fut: impl std::future::Future<Output = anyhow::Result<T>>) -> Result<T, String> {
    runtime_block_on(fut)?.map_err(|e| format!("{e:#}"))
}

#[derive(Debug, Clone, Default)]
pub enum Client {
    #[default]
    Native,
    #[cfg(any(test, feature = "fixture"))]
    Fixture(std::sync::Arc<std::sync::Mutex<std::collections::HashSet<PathBuf>>>),
}

impl Client {
    #[cfg(any(test, feature = "fixture"))]
    pub fn fixture() -> Self {
        Self::Fixture(Default::default())
    }
    pub fn is_fixture(&self) -> bool {
        #[cfg(any(test, feature = "fixture"))]
        {
            matches!(self, Self::Fixture(_))
        }
        #[cfg(not(any(test, feature = "fixture")))]
        {
            false
        }
    }
    pub fn from_args() -> Self {
        #[cfg(feature = "fixture")]
        if std::env::args().any(|arg| arg == "--fixture") {
            return Self::fixture();
        }
        Self::Native
    }

    pub fn inspect(&self, path: &Path) -> Result<Snapshot, String> {
        self.inspect_inner(path, &AtomicBool::new(false), |_| {})
    }

    #[cfg(feature = "gui")]
    pub fn inspect_progress(
        &self,
        path: &Path,
        cancelled: &AtomicBool,
        progress: &InspectionReporter,
    ) -> Result<Snapshot, String> {
        self.inspect_inner(path, cancelled, |event| progress.send(event))
    }

    fn inspect_inner(
        &self,
        path: &Path,
        cancelled: &AtomicBool,
        progress: impl Fn(InspectProgress) + Sync,
    ) -> Result<Snapshot, String> {
        #[cfg(any(test, feature = "fixture"))]
        if let Self::Fixture(done) = self {
            let result = fixture(path, done.lock().unwrap().contains(path));
            if let Ok(s) = &result {
                progress(InspectProgress::Local(Box::new(s.local.clone())));
                #[cfg(feature = "fixture")]
                if path.ends_with("endfield-update") {
                    let milliseconds = std::env::var("GRIFFR_FIXTURE_INSPECT_DELAY_MS")
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(0)
                        .min(8000);
                    let until = Instant::now() + Duration::from_millis(milliseconds);
                    while Instant::now() < until {
                        if cancelled.load(Ordering::Acquire) {
                            return Err("Inspection superseded".into());
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
                progress(InspectProgress::LaunchChecked);
                progress(InspectProgress::UpdateChecked);
            }
            return result;
        }
        if cancelled.load(Ordering::Acquire) {
            return Err("Inspection superseded".into());
        }
        let snap = block_on(griffr_runtime::inspect_local(path))?;
        let local = snap.local;
        let launch_state = snap.launch_state;
        progress(InspectProgress::Local(Box::new(local.clone())));

        let target = local.target();
        let path_buf = local.path.clone();
        let pool_cfg = griffr_runtime::task_pool::TaskPoolConfig::default();
        let (preflight, remote) = runtime_block_on(async move {
            let launch_fut = async {
                griffr_runtime::prepare_launch(&path_buf, pool_cfg)
                    .await
                    .map(|_| ())
            };
            let remote_fut = async {
                match target {
                    Ok(target) => griffr_runtime::query_remote_release(&target).await,
                    Err(e) => Err(e),
                }
            };
            futures_util::join!(launch_fut, remote_fut)
        })?;
        progress(InspectProgress::LaunchChecked);
        progress(InspectProgress::UpdateChecked);
        if cancelled.load(Ordering::Acquire) {
            return Err("Inspection superseded".into());
        }

        let preflight = preflight.map_err(|e| format!("{e:#}"));
        let update = remote.map_err(|e| format!("{e:#}")).and_then(|remote| {
            if !remote.matches_local(&local) {
                return Err("Remote game or channel does not match local install; retry.".into());
            }
            Ok(Remote {
                version: remote.version,
            })
        });
        Ok(Snapshot {
            local,
            update,
            preflight,
            launch_state: Some(launch_state),
        })
    }

    pub fn game_icon(&self, game: &str) -> Option<PathBuf> {
        if !matches!(game, "arknights" | "endfield") {
            return None;
        }
        let cache = crate::library::cache_dir()?.join("launcher-icons");
        let game_id = griffr_core::GameId::new(game);
        block_on(griffr_runtime::fetch_game_icon(&game_id, &cache, false)).ok()
    }

    pub fn background(&self, local: &Local) -> Option<PathBuf> {
        if local.backend != "hypergryph" {
            return None;
        }
        #[cfg(any(test, feature = "fixture"))]
        if self.is_fixture() {
            let dir = PathBuf::from(std::env::var_os("GRIFFR_FIXTURE_MEDIA_DIR")?);
            let raw = std::fs::read(dir.join(format!("{}.json", local.game.as_deref()?))).ok()?;
            let data: serde_json::Value = serde_json::from_slice(&raw).ok()?;
            let bg = data.get("background")?.get("main_bg_image")?;
            let digest = bg.get("md5")?.as_str()?;
            let name = if local.game.as_deref() == Some("endfield") {
                "endfield.webp"
            } else {
                "arknights.png"
            };
            let path = dir.join(name);
            let bytes = std::fs::read(&path).ok()?;
            use md5::{Digest, Md5};
            return (griffr_core::to_hex(&Md5::digest(&bytes)) == digest).then_some(path);
        }
        let cache = crate::library::cache_dir()?.join("launcher-media");
        block_on(griffr_runtime::fetch_background_cache(local, &cache))
            .ok()
            .flatten()
    }

    pub fn news(&self, local: &Local) -> Result<Vec<griffr_runtime::NewsSection>, String> {
        #[cfg(any(test, feature = "fixture"))]
        if self.is_fixture() {
            return Ok(vec![griffr_runtime::NewsSection {
                tab_name: "公告".into(),
                items: vec![griffr_runtime::NewsItem {
                    id: "fixture".into(),
                    text: "FIXTURE ONLY: 官方公告測試項目".into(),
                    date_label: Some("2026-12-26".into()),
                    url: Some("https://www.gryphline.com/".into()),
                }],
            }]);
        }
        block_on(griffr_runtime::fetch_news(local))
    }

    pub fn execute(&self, action: Action, path: &Path) -> Result<String, String> {
        let snap = self.inspect(path)?;
        self.execute_job(action, &snap, |_| {})
    }

    pub fn execute_job(
        &self,
        action: Action,
        snapshot: &Snapshot,
        mut observe: impl FnMut(LauncherEvent),
    ) -> Result<String, String> {
        let path = &snapshot.local.path;
        #[cfg(any(test, feature = "fixture"))]
        if let Self::Fixture(done) = self {
            use griffr_core::{
                DeliveryKind, ProgressLane, ProgressUnit, ProgressUpdate, UpdatePreview,
            };
            if matches!(action, Action::UpdatePreview) {
                observe(LauncherEvent::UpdatePlan {
                    plan: UpdatePreview {
                        from_version: snapshot.local.version.clone().unwrap_or_default(),
                        target_version: snapshot
                            .update
                            .as_ref()
                            .map(|r| r.version.clone())
                            .unwrap_or_default(),
                        delivery: DeliveryKind::Patch,
                        declared_transfer_bytes: Some(4 * 1024 * 1024 * 1024),
                        available_install_bytes: Some(32 * 1024 * 1024 * 1024),
                    },
                });
                return Ok("Fixture: read-only update plan".into());
            }
            if matches!(action, Action::Launch | Action::LaunchPreflight) {
                return Ok("FIXTURE ONLY: Launch; no process started.".into());
            }
            let lane = if matches!(
                action,
                Action::Verify | Action::VerifyPreview | Action::Repair
            ) {
                ProgressLane::INTEGRITY_VERIFY
            } else if matches!(action, Action::Recover) {
                ProgressLane::ARCHIVE_PATCH
            } else {
                ProgressLane::ARCHIVE_DOWNLOAD
            };
            let unit = if lane == ProgressLane::ARCHIVE_DOWNLOAD {
                ProgressUnit::Bytes
            } else {
                ProgressUnit::Items
            };
            let total = if unit == ProgressUnit::Bytes {
                4 * 1024 * 1024 * 1024
            } else {
                100
            };
            observe(LauncherEvent::Progress {
                update: ProgressUpdate::Started {
                    lane,
                    unit,
                    total: Some(total),
                },
            });
            for i in 1..=8 {
                std::thread::sleep(Duration::from_millis(120));
                observe(LauncherEvent::Progress {
                    update: ProgressUpdate::Advanced {
                        lane,
                        finished: total * i / 8,
                        total: Some(total),
                        item: None,
                    },
                });
            }
            observe(LauncherEvent::Progress {
                update: ProgressUpdate::Finished { lane },
            });
            if matches!(action, Action::Verify | Action::Repair) {
                observe(LauncherEvent::Verification {
                    issues: if matches!(action, Action::Verify) {
                        2
                    } else {
                        0
                    },
                    repaired: matches!(action, Action::Repair),
                });
            }
            if action.modifies_install() {
                done.lock().unwrap().insert(path.clone());
            }
            return Ok(format!(
                "FIXTURE ONLY: {}; no files or processes changed.",
                action.name()
            ));
        }

        // Recheck persisted identity and recovery state in-process before acting.
        let current = block_on(griffr_runtime::inspect_local(path))?;
        let current_local = current.local;
        if current_local != snapshot.local {
            return Err("Install identity or version changed; refresh before acting.".into());
        }
        if (action.modifies_install() || action == Action::Launch)
            && (
                current.launch_state.recovery,
                &current.launch_state.pending_target,
            ) != (
                snapshot
                    .launch_state
                    .as_ref()
                    .map(|s| s.recovery)
                    .unwrap_or(LaunchRecovery::None),
                &snapshot
                    .launch_state
                    .as_ref()
                    .and_then(|s| s.pending_target.clone()),
            )
        {
            return Err("Install recovery state changed; refresh before acting.".into());
        }

        if matches!(action, Action::Launch | Action::LaunchPreflight) {
            let pool_cfg = griffr_runtime::task_pool::TaskPoolConfig::default();
            let plan = block_on(griffr_runtime::prepare_launch(path, pool_cfg))?;
            if action == Action::LaunchPreflight {
                return Ok(format!(
                    "Launch preflight ready: {}",
                    plan.exe_path.display()
                ));
            }
            if plan.is_game_running() {
                return Err("Game process is already running.".into());
            }
            let child = block_on(plan.start())?;
            return Ok(format!("Game process started (PID {}).", child.id()));
        }

        use griffr_runtime::commands::{BatchOptions, EventSender};
        use griffr_runtime::ProgressSender;
        let (progress_tx, progress_rx) = ProgressSender::channel();
        let (event_tx, event_rx) = EventSender::channel();
        let mut ctx = griffr_runtime::commands::OperationContext {
            dry_run: false,
            progress: progress_tx,
            events: event_tx,
            ..Default::default()
        };
        let overrides = griffr_runtime::commands::InstallTargetOverrideArgs::default();
        let batch = BatchOptions::default();
        let path_buf = path.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let result: Result<String, String> = block_on(async move {
                    match action {
                        Action::UpdatePreview | Action::Update => {
                            ctx.dry_run = action == Action::UpdatePreview;
                            griffr_runtime::commands::update_installations(
                                vec![path_buf],
                                overrides,
                                Vec::new(),
                                false,
                                None,
                                false,
                                batch,
                                griffr_runtime::PatchApplyOptions::default(),
                                ctx,
                            )
                            .await?;
                            Ok(if action == Action::UpdatePreview {
                                "Read-only update preview finished".into()
                            } else {
                                "Update finished".into()
                            })
                        }
                        Action::Recover => {
                            griffr_runtime::commands::predownload_resume(path_buf, ctx).await?;
                            Ok("Patch resume finished; verifying files is recommended".into())
                        }
                        Action::Verify | Action::VerifyPreview | Action::Repair => {
                            ctx.dry_run = action == Action::VerifyPreview;
                            griffr_runtime::commands::verify_installations(
                                vec![path_buf],
                                None,
                                overrides,
                                false,
                                matches!(action, Action::Repair),
                                Vec::new(),
                                false,
                                false,
                                None,
                                batch,
                                ctx,
                            )
                            .await?;
                            Ok(format!("{} finished", action.name()))
                        }
                        Action::Launch | Action::LaunchPreflight => unreachable!(),
                    }
                });
                let _ = done_tx.send(result);
            });
            let result;
            loop {
                while let Some(update) = progress_rx.try_recv() {
                    observe(LauncherEvent::Progress { update });
                }
                while let Some(event) = event_rx.try_recv() {
                    if let griffr_runtime::commands::CommandEvent::Launcher(event) = event {
                        observe(event);
                    }
                }
                match done_rx.recv_timeout(Duration::from_millis(40)) {
                    Ok(r) => {
                        result = r;
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("Operation worker stopped".into())
                    }
                }
            }
            while let Some(update) = progress_rx.try_recv() {
                observe(LauncherEvent::Progress { update });
            }
            while let Some(event) = event_rx.try_recv() {
                if let griffr_runtime::commands::CommandEvent::Launcher(event) = event {
                    observe(event);
                }
            }
            result
        })
    }
}
#[cfg(any(test, feature = "fixture"))]
pub const FIXTURES: [&str; 4] = [
    "/fixture/arknights-ready",
    "/fixture/endfield-update",
    "/fixture/arknights-blocked",
    "/fixture/endfield-offline",
];
#[cfg(any(test, feature = "fixture"))]
fn fixture(path: &Path, completed: bool) -> Result<Snapshot, String> {
    let p = path.to_str().unwrap_or("");
    if !FIXTURES.contains(&p) {
        return Err("Select one of the synthetic fixture paths".into());
    }
    let endfield = p.contains("endfield");
    let (backend, region, channel) = if p.ends_with("arknights-blocked") {
        ("yostar", "en", None)
    } else if p.ends_with("endfield-update") {
        (
            "hypergryph",
            "sg",
            Some(griffr_core::ChannelId::SG_OFFICIAL),
        )
    } else if p.ends_with("endfield-offline") {
        (
            "hypergryph",
            "cn",
            Some(griffr_core::ChannelId::CN_OFFICIAL),
        )
    } else {
        ("hypergryph", "cn", Some(griffr_core::ChannelId::BILIBILI))
    };
    let channel = channel.map(|id| id.to_string());
    let local = Local {
        path: path.to_owned(),
        backend: backend.into(),
        version: Some(
            if endfield && completed {
                "1.7.2"
            } else if endfield {
                "1.6.4"
            } else {
                "80.0.0"
            }
            .into(),
        ),
        game: Some(if endfield { "endfield" } else { "arknights" }.into()),
        region: Some(region.into()),
        channel: channel.clone(),
        sub_channel: channel,
    };
    let update = if p.ends_with("offline") {
        Err("Synthetic network outage".into())
    } else {
        Ok(Remote {
            version: if p.ends_with("update") {
                "1.7.2".into()
            } else {
                local.version.clone().unwrap()
            },
        })
    };
    let preflight = if p.ends_with("blocked") && !completed {
        Err("Synthetic interrupted install-change; launch refused by runtime".into())
    } else {
        Ok(())
    };
    let launch_state = Some(LaunchState {
        recovery: if p.ends_with("blocked") && !completed {
            LaunchRecovery::ResumePatch
        } else {
            LaunchRecovery::None
        },
        pending_target: (p.ends_with("blocked") && !completed).then(|| "80.0.0".into()),
        available_install_bytes: Some(32 * 1024 * 1024 * 1024),
    });
    Ok(Snapshot {
        local,
        update,
        preflight,
        launch_state,
    })
}

pub fn fixture_local(path: &Path) -> Option<Local> {
    #[cfg(any(test, feature = "fixture"))]
    {
        fixture(path, false).ok().map(|snapshot| snapshot.local)
    }
    #[cfg(not(any(test, feature = "fixture")))]
    {
        let _ = path;
        None
    }
}

pub fn fixture_paths() -> &'static [&'static str] {
    #[cfg(any(test, feature = "fixture"))]
    return &FIXTURES;
    #[cfg(not(any(test, feature = "fixture")))]
    return &[];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_states() {
        for (path, primary) in FIXTURES.iter().zip([
            Primary::Launch,
            Primary::PreviewUpdate,
            Primary::ResumePatch,
            Primary::Launch,
        ]) {
            assert_eq!(
                Client::fixture()
                    .inspect(Path::new(path))
                    .unwrap()
                    .primary(),
                primary
            );
        }
    }

    #[test]
    fn local_identity_display_is_preserved() {
        let local = Local {
            path: PathBuf::from("D:/Games/Arknights"),
            backend: "hypergryph".into(),
            region: Some("cn".into()),
            channel: Some("2".into()),
            sub_channel: Some("2".into()),
            version: Some("80.0.0".into()),
            game: Some("arknights".into()),
        };
        assert_eq!(local.identity(), "China / Bilibili (2/2)");
        assert_eq!(local.display_channel(), "CN · Bilibili");
    }

    #[test]
    fn fixture_launch_has_no_side_effect() {
        assert!(Client::fixture()
            .execute(Action::Launch, Path::new(FIXTURES[0]))
            .unwrap()
            .contains("no process started"));
    }

    #[test]
    fn fixture_update_recovery_and_verification_transitions() {
        let client = Client::fixture();
        let path = Path::new(FIXTURES[1]);
        let original = client.inspect(path).unwrap();
        let mut events = Vec::new();
        client
            .execute_job(Action::UpdatePreview, &original, |e| events.push(e))
            .unwrap();
        assert!(
            matches!(&events[0],LauncherEvent::UpdatePlan {plan} if plan.target_version=="1.7.2")
        );
        assert_eq!(
            client.inspect(path).unwrap().primary(),
            Primary::PreviewUpdate
        );
        client
            .execute_job(Action::Update, &original, |e| events.push(e))
            .unwrap();
        assert_eq!(client.inspect(path).unwrap().primary(), Primary::Launch);
        let recovery = client.inspect(Path::new(FIXTURES[2])).unwrap();
        assert_eq!(recovery.primary(), Primary::ResumePatch);
        client
            .execute_job(Action::Recover, &recovery, |e| events.push(e))
            .unwrap();
        assert_eq!(
            client.inspect(Path::new(FIXTURES[2])).unwrap().primary(),
            Primary::Launch
        );
        client
            .execute_job(Action::Verify, &original, |e| events.push(e))
            .unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            LauncherEvent::Verification {
                issues: 2,
                repaired: false
            }
        )));
    }

    #[test]
    fn superseded_inspection_stops_before_io() {
        let token = AtomicBool::new(true);
        let (sender, _receiver) = async_channel::unbounded();
        let reporter = InspectionReporter(sender);
        let err = Client::Native
            .inspect_progress(Path::new("unused"), &token, &reporter)
            .unwrap_err();
        assert_eq!(err, "Inspection superseded");
    }
}
