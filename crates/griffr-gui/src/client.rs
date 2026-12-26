//! Thin adapter for the existing CLI. No patch or launch implementation here.
use griffr_core::{LaunchRecovery, LaunchState, LauncherEvent, LauncherEventRecord};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Local {
    pub path: PathBuf,
    pub backend: String,
    pub region: Option<String>,
    pub channel: Option<String>,
    pub sub_channel: Option<String>,
    pub version: Option<String>,
    pub known_game: Option<String>,
    pub known_region: Option<String>,
    pub known_channel: Option<String>,
    pub known_sub_channel: Option<String>,
}
impl Local {
    pub fn title(&self) -> String {
        match self.known_game.as_deref() {
            Some("arknights") => "Arknights".into(),
            Some("endfield") => "Arknights: Endfield".into(),
            Some(s) => s.to_owned(),
            None => "Unknown game".into(),
        }
    }
    /// Compact, truthful region/provider label for the launcher chrome.
    pub fn display_channel(&self) -> String {
        use griffr_core::ChannelId;
        let region = match self.known_region.as_deref().or(self.region.as_deref()) {
            Some("cn") => "CN",
            Some("sg") => "Global",
            Some("en") => "EN",
            Some("jp") => "JP",
            Some("kr") => "KR",
            Some(x) => x,
            None => "?",
        };
        let channel = self.known_channel.as_deref().or(self.channel.as_deref());
        let sub = self
            .known_sub_channel
            .as_deref()
            .or(self.sub_channel.as_deref());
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
    pub fn identity(&self) -> String {
        use griffr_core::ChannelId;
        let region_id = self
            .known_region
            .as_deref()
            .or(self.region.as_deref())
            .unwrap_or("unknown");
        let region = match region_id {
            "cn" => "China",
            "sg" => "Global",
            "jp" => "Japan",
            "kr" => "Korea",
            "en" => "Global (YoStar)",
            other => other,
        };
        let channel = self.known_channel.as_deref().or(self.channel.as_deref());
        let sub_channel = self
            .known_sub_channel
            .as_deref()
            .or(self.sub_channel.as_deref());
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
#[derive(Debug, Clone, Deserialize)]
pub struct Remote {
    pub version: String,
    backend: String,
    game: String,
    region: String,
    channel: String,
    sub_channel: String,
}
impl Remote {
    fn matches_local(&self, local: &Local) -> bool {
        self.backend == local.backend
            && local
                .known_game
                .as_ref()
                .is_some_and(|game| *game == self.game)
            && local
                .known_region
                .as_ref()
                .is_none_or(|region| *region == self.region)
            && local
                .known_channel
                .as_ref()
                .is_none_or(|channel| *channel == self.channel)
            && local
                .known_sub_channel
                .as_ref()
                .is_none_or(|channel| *channel == self.sub_channel)
    }
}
#[derive(Debug, Deserialize)]
struct Report {
    local: Option<Local>,
    remote: Option<Remote>,
    launch_state: Option<LaunchState>,
    remote_error: Option<String>,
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
    pub fn args(self, path: &Path) -> Vec<OsString> {
        let (cmd, dry_run) = match self {
            Self::Launch => ("launch", false),
            Self::LaunchPreflight => ("launch", true),
            Self::UpdatePreview => ("update", true),
            Self::VerifyPreview => ("verify", true),
            Self::Update => ("update", false),
            Self::Recover => ("recover", false),
            Self::Verify | Self::Repair => ("verify", false),
        };
        let mut args = vec![cmd.into(), "--path".into(), path.as_os_str().to_owned()];
        if dry_run {
            args.push("--dry-run".into());
        }
        if matches!(self, Self::Repair) {
            args.push("--repair".into());
        }
        args
    }
}
fn info_args(path: &Path, remote: bool) -> Vec<OsString> {
    vec![
        "info".into(),
        "--path".into(),
        path.as_os_str().to_owned(),
        if remote { "--remote" } else { "--local-only" }.into(),
        "--output".into(),
        "json".into(),
    ]
}

#[derive(Debug, Clone)]
pub enum Client {
    Cli(PathBuf),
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
    pub fn from_args() -> Result<Self, String> {
        #[cfg(feature = "fixture")]
        if std::env::args().any(|arg| arg == "--fixture") {
            return Ok(Self::fixture());
        }
        Self::sibling()
    }
    pub fn sibling() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let path = exe.with_file_name(if cfg!(windows) {
            "griffr.exe"
        } else {
            "griffr"
        });
        Ok(Self::Cli(path))
    }
    pub fn inspect(&self, path: &Path) -> Result<Snapshot, String> {
        self.inspect_inner(path, &AtomicBool::new(false), |_| {})
    }

    /// Local identity is published first. Independent launch and release queries
    /// then run concurrently, and only their matching complete snapshot grants actions.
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
                        thread::sleep(Duration::from_millis(20));
                    }
                }
                progress(InspectProgress::LaunchChecked);
                progress(InspectProgress::UpdateChecked);
            }
            return result;
        }
        let report = self.report_cancel(path, false, Some(cancelled))?;
        let local = report.local.ok_or("No recognized install in CLI result")?;
        let launch_state = report.launch_state;
        progress(InspectProgress::Local(Box::new(local.clone())));
        let exe = match self {
            Self::Cli(exe) => exe,
            #[cfg(any(test, feature = "fixture"))]
            Self::Fixture(_) => unreachable!(),
        };
        let (preflight, update) = thread::scope(|scope| {
            let launch = scope.spawn(|| {
                let result = run_cancellable(
                    exe,
                    &Action::LaunchPreflight.args(&local.path),
                    Duration::from_secs(90),
                    cancelled,
                )
                .map(|_| ());
                progress(InspectProgress::LaunchChecked);
                result
            });
            let result = self.report_cancel(&local.path, true, Some(cancelled));
            progress(InspectProgress::UpdateChecked);
            (
                launch
                    .join()
                    .unwrap_or_else(|_| Err("Launch inspection failed".into())),
                result,
            )
        });
        if cancelled.load(Ordering::Acquire) {
            return Err("Inspection superseded".into());
        }
        let update = match update {
            Err(e) => Err(e),
            Ok(report) => {
                if report.local.as_ref() != Some(&local) {
                    return Err("Install changed during refresh; retry.".into());
                }
                match report.remote {
                    Some(remote) if remote.matches_local(&local) => Ok(remote),
                    Some(_) => {
                        return Err(
                            "Remote game or channel does not match local install; retry.".into(),
                        )
                    }
                    None => Err(report
                        .remote_error
                        .unwrap_or_else(|| "No remote version returned".into())),
                }
            }
        };
        // Both read-only checks pertain to the same local state. The live
        // action path independently rechecks identity and recovery before execution.
        Ok(Snapshot {
            local,
            update,
            preflight,
            launch_state,
        })
    }
    pub fn game_icon(&self, game: &str) -> Option<PathBuf> {
        if !matches!(game, "arknights" | "endfield") {
            return None;
        }
        let (exe, cache, offline) = match self {
            Self::Cli(exe) => (
                exe.clone(),
                dirs::cache_dir()?.join("griffr").join("launcher-icons"),
                false,
            ),
            #[cfg(any(test, feature = "fixture"))]
            Self::Fixture(_) => (
                PathBuf::from(std::env::var_os("GRIFFR_FIXTURE_ICON_CLI")?),
                PathBuf::from(std::env::var_os("GRIFFR_FIXTURE_ICON_CACHE")?),
                true,
            ),
        };
        let mut args: Vec<OsString> = vec![
            "debug".into(),
            "get-game-icon".into(),
            "--game".into(),
            game.into(),
            "--cache-dir".into(),
            cache.as_os_str().to_owned(),
        ];
        if offline {
            args.push("--offline".into());
        }
        let output = run(&exe, &args, Duration::from_secs(12)).ok()?;
        let value: serde_json::Value = serde_json::from_str(&output).ok()?;
        if value.get("game")?.as_str() != Some(game) {
            return None;
        }
        let path = PathBuf::from(value.get("cached_icon")?.as_str()?);
        (path.parent() == Some(cache.as_path()) && path.is_file()).then_some(path)
    }
    pub fn background(&self, local: &Local) -> Option<PathBuf> {
        if local.backend != "hypergryph" {
            return None;
        }
        let game = local.known_game.as_deref()?;
        #[cfg(any(test, feature = "fixture"))]
        if self.is_fixture() {
            let dir = PathBuf::from(std::env::var_os("GRIFFR_FIXTURE_MEDIA_DIR")?);
            let data: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.join(format!("{game}.json"))).ok()?)
                    .ok()?;
            let bg = data.get("background")?.get("main_bg_image")?;
            let digest = bg.get("md5")?.as_str()?;
            let name = if game == "endfield" {
                "endfield.webp"
            } else {
                "arknights.png"
            };
            let path = dir.join(name);
            let bytes = std::fs::read(&path).ok()?;
            use md5::{Digest, Md5};
            if griffr_core::to_hex(&Md5::digest(&bytes)) == digest {
                return Some(path);
            }
            return None;
        }
        let region = local.known_region.as_deref()?;
        let channel = local.known_channel.as_deref()?;
        let sub = local.known_sub_channel.as_deref()?;
        let cache = dirs::cache_dir()?.join("griffr").join("launcher-media");
        let args: Vec<OsString> = vec![
            "debug".into(),
            "get-media".into(),
            "--game".into(),
            game.into(),
            "--region".into(),
            region.into(),
            "--channel".into(),
            channel.into(),
            "--sub-channel".into(),
            sub.into(),
            "--language".into(),
            if region == "cn" { "zh-cn" } else { "en-us" }.into(),
            "--background-cache".into(),
            cache.as_os_str().to_owned(),
        ];
        let exe = match self {
            Self::Cli(exe) => exe,
            #[cfg(any(test, feature = "fixture"))]
            Self::Fixture(_) => return None,
        };
        let output = run(exe, &args, Duration::from_secs(45)).ok()?;
        let value: serde_json::Value = serde_json::from_str(&output).ok()?;
        let path = PathBuf::from(value.get("cached_background")?.as_str()?);
        (path.parent() == Some(cache.as_path()) && path.is_file()).then_some(path)
    }
    fn report(&self, path: &Path, remote: bool) -> Result<Report, String> {
        self.report_cancel(path, remote, None)
    }
    fn report_cancel(
        &self,
        path: &Path,
        remote: bool,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Report, String> {
        let exe = match self {
            Self::Cli(exe) => exe,
            #[cfg(any(test, feature = "fixture"))]
            Self::Fixture(_) => return Err("no fixture process".into()),
        };
        let args = info_args(path, remote);
        let timeout = Duration::from_secs(45);
        let stdout = if let Some(cancelled) = cancelled {
            run_cancellable(exe, &args, timeout, cancelled)?
        } else {
            run(exe, &args, timeout)?
        };
        serde_json::from_str(&stdout)
            .map_err(|e| format!("CLI did not return a valid info report: {e}"))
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
        let exe = match self {
            Self::Cli(exe) => exe,
            #[cfg(any(test, feature = "fixture"))]
            Self::Fixture(_) => unreachable!(),
        };
        // Recheck exact registered install before any action. GUI state is not mutation authority.
        let current = self.report(path, false)?;
        if current.local.as_ref() != Some(&snapshot.local) {
            return Err("Install identity or version changed; refresh before acting.".into());
        }
        if (action.modifies_install() || action == Action::Launch)
            && current
                .launch_state
                .as_ref()
                .map(|s| (&s.recovery, &s.pending_target))
                != snapshot
                    .launch_state
                    .as_ref()
                    .map(|s| (&s.recovery, &s.pending_target))
        {
            return Err("Install recovery state changed; refresh before acting.".into());
        }
        let events = tempfile::tempdir().map_err(|e| e.to_string())?;
        let events_path = events.path().join("progress.jsonl");
        let mut args = action.args(path);
        args.extend(["--events-out".into(), events_path.as_os_str().to_owned()]);
        // No fixed timeout or forced kill for integrity/update/repair/recovery.
        let timeout = matches!(
            action,
            Action::Launch | Action::LaunchPreflight | Action::UpdatePreview
        )
        .then(|| Duration::from_secs(120));
        run_observed(exe, &args, timeout, Some((&events_path, &mut observe)))
    }
    pub fn execute(&self, action: Action, path: &Path) -> Result<String, String> {
        let exe = match self {
            Self::Cli(exe) => exe,
            #[cfg(any(test, feature = "fixture"))]
            Self::Fixture(_) => {
                return Ok(format!("FIXTURE ONLY: {:?}; no process started.", action))
            }
        };
        if action.modifies_install() {
            return Err("Use the confirmed operation path".into());
        }
        run(exe, &action.args(path), Duration::from_secs(90))
    }
}
fn read_pipe(mut input: impl Read) -> Vec<u8> {
    // Drain to avoid pipe deadlock. Keep a bounded diagnostic/output buffer.
    let mut kept = Vec::new();
    let mut buffer = [0; 8192];
    while let Ok(n) = input.read(&mut buffer) {
        if n == 0 {
            break;
        }
        let keep = n.min((256 * 1024usize).saturating_sub(kept.len()));
        kept.extend_from_slice(&buffer[..keep]);
    }
    kept
}
fn run(exe: &Path, args: &[OsString], timeout: Duration) -> Result<String, String> {
    run_observed(exe, args, Some(timeout), None)
}
fn run_cancellable(
    exe: &Path,
    args: &[OsString],
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<String, String> {
    run_observed_inner(exe, args, Some(timeout), None, Some(cancelled))
}
fn run_observed(
    exe: &Path,
    args: &[OsString],
    timeout: Option<Duration>,
    observation: Option<(&Path, &mut dyn FnMut(LauncherEvent))>,
) -> Result<String, String> {
    run_observed_inner(exe, args, timeout, observation, None)
}
fn run_observed_inner(
    exe: &Path,
    args: &[OsString],
    timeout: Option<Duration>,
    mut observation: Option<(&Path, &mut dyn FnMut(LauncherEvent))>,
    cancelled: Option<&AtomicBool>,
) -> Result<String, String> {
    if cancelled.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err("Inspection superseded".into());
    }
    let mut command = Command::new(exe);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("Cannot start sibling CLI {}: {e}", exe.display()))?;
    let out = child.stdout.take().expect("stdout piped");
    let err = child.stderr.take().expect("stderr piped");
    let stdout = thread::spawn(move || read_pipe(out));
    let stderr = thread::spawn(move || read_pipe(err));
    let start = Instant::now();
    let mut tail = EventTail::default();
    let status = loop {
        // Cancellation is only supplied to read-only inspection invocations.
        if cancelled.is_some_and(|c| c.load(Ordering::Acquire)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Inspection superseded".into());
        }
        if let Some((path, observe)) = observation.as_mut() {
            tail.poll(path, observe);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if timeout.is_none_or(|limit| start.elapsed() < limit) => {
                thread::sleep(Duration::from_millis(80))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("CLI exceeded its read/preflight time limit".into());
            }
            Err(e) => {
                return Err(format!(
                    "Could not observe CLI process: {e}; refresh install state."
                ));
            }
        }
    };
    if let Some((path, observe)) = observation.as_mut() {
        tail.poll(path, observe);
        tail.finish(observe);
    }
    // Do not wait indefinitely for a spawned game that might inherit the pipes.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !(stdout.is_finished() && stderr.is_finished()) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let out = if stdout.is_finished() {
        stdout.join().unwrap_or_default()
    } else {
        Vec::new()
    };
    let err = if stderr.is_finished() {
        stderr.join().unwrap_or_default()
    } else {
        Vec::new()
    };
    if status.success() {
        Ok(String::from_utf8_lossy(&out).into_owned())
    } else {
        Err(format!(
            "CLI returned {status}: {}",
            String::from_utf8_lossy(if err.is_empty() { &out } else { &err })
        ))
    }
}

#[derive(Default)]
struct EventTail {
    file: Option<std::fs::File>,
    partial: Vec<u8>,
    discarding: bool,
}
impl EventTail {
    fn poll(&mut self, path: &Path, observe: &mut dyn FnMut(LauncherEvent)) {
        if self.file.is_none() {
            self.file = std::fs::File::open(path).ok();
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let mut chunk = [0; 8192];
        while let Ok(n) = file.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let mut data = &chunk[..n];
            if self.discarding {
                let Some(offset) = data.iter().position(|b| *b == b'\n') else {
                    continue;
                };
                self.discarding = false;
                data = &data[offset + 1..];
            }
            self.partial.extend_from_slice(data);
            while let Some(offset) = self.partial.iter().position(|b| *b == b'\n') {
                let record = self.partial.drain(..=offset).collect::<Vec<_>>();
                if record.len() <= 256 * 1024 {
                    Self::decode(&record, observe);
                }
            }
            if self.partial.len() > 256 * 1024 {
                self.partial.clear();
                self.discarding = true;
            }
        }
    }
    fn finish(&mut self, observe: &mut dyn FnMut(LauncherEvent)) {
        if !self.discarding && !self.partial.is_empty() {
            Self::decode(&self.partial, observe);
        }
        self.partial.clear();
    }
    fn decode(bytes: &[u8], observe: &mut dyn FnMut(LauncherEvent)) {
        if let Ok(record) = serde_json::from_slice::<LauncherEventRecord>(bytes) {
            if record.schema_version == LauncherEventRecord::SCHEMA_VERSION {
                observe(record.event);
            }
        }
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
    let local = Local {
        path: path.to_owned(),
        backend: "hypergryph".into(),
        region: None,
        channel: None,
        sub_channel: None,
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
        known_game: Some(if endfield { "endfield" } else { "arknights" }.into()),
        known_region: Some("cn".into()),
        known_channel: Some(griffr_core::ChannelId::BILIBILI.to_string()),
        known_sub_channel: Some(griffr_core::ChannelId::BILIBILI.to_string()),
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
            backend: local.backend.clone(),
            game: local.known_game.clone().unwrap(),
            region: local.known_region.clone().unwrap(),
            channel: local.known_channel.clone().unwrap(),
            sub_channel: local.known_sub_channel.clone().unwrap(),
        })
    };
    let preflight = if p.ends_with("blocked") && !completed {
        Err("Synthetic interrupted install-change; launch refused by CLI".into())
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
    fn command_args_are_not_shell() {
        let p = Path::new("path with spaces & ; --force");
        for action in [
            Action::Launch,
            Action::LaunchPreflight,
            Action::UpdatePreview,
            Action::VerifyPreview,
        ] {
            let args = action.args(p);
            assert_eq!(args[1], "--path");
            assert_eq!(args[2], p.as_os_str());
            assert!(!args.iter().any(|x| x == "--force" || x == "--repair"));
        }
        assert_eq!(Action::Launch.args(p).len(), 3);
        assert_eq!(Action::LaunchPreflight.args(p)[3], "--dry-run");
    }
    #[test]
    fn deserialize_actual_shape() {
        let raw = r#"{"local":{"path":"D:/Games/Arknights","backend":"hypergryph","known_game":"arknights","known_region":"cn","known_channel":"2","known_sub_channel":"2","version":"80.0.0"},"remote":null,"remote_error":null,"media":null}"#;
        let report: Report = serde_json::from_str(raw).unwrap();
        assert_eq!(report.local.unwrap().identity(), "China / Bilibili (2/2)");
    }
    #[test]
    fn fixture_launch_has_no_side_effect() {
        assert!(Client::fixture()
            .execute(Action::Launch, Path::new(FIXTURES[0]))
            .unwrap()
            .contains("no process started"));
    }
    #[cfg(unix)]
    #[test]
    fn cli_adapter_round_trip_and_identity_guard() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let exe = temp.path().join("griffr");
        // Fake CLI accepts only expected argument vectors; never launches a game.
        let script = r#"#!/bin/sh
set -eu
test "$2" = "--path"
test "$3" = "/fixture/path with spaces; --force"
case "$1" in
  launch)
    test "$4" = "--dry-run" && test "$#" = 4
    ;;
  info)
    test "$5" = "--output" && test "$6" = "json" && test "$#" = 6
    case "$4" in
      --local-only) printf '%s' '{"local":{"path":"/fixture/path with spaces; --force","backend":"hypergryph","known_game":"arknights","known_region":"cn","known_channel":"2","known_sub_channel":"2","version":"80.0.0"},"remote":null}' ;;
      --remote) printf '%s' '{"local":{"path":"/fixture/path with spaces; --force","backend":"hypergryph","known_game":"arknights","known_region":"cn","known_channel":"2","known_sub_channel":"2","version":"80.0.0"},"remote":{"backend":"hypergryph","game":"arknights","region":"cn","channel":"2","sub_channel":"2","version":"80.0.0"}}' ;;
      *) exit 42 ;;
    esac
    ;;
  *) exit 43 ;;
esac
"#;
        std::fs::write(&exe, script).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let client = Client::Cli(exe.clone());
        let path = Path::new("/fixture/path with spaces; --force");
        let first = client.inspect(path).unwrap();
        assert_eq!(first.primary(), Primary::Launch);
        assert_eq!(first.local.identity(), "China / Bilibili (2/2)");
        // A report for the wrong remote channel must not become an offline-launch state.
        std::fs::write(
            &exe,
            script.replace(
                r#""channel":"2","sub_channel":"2","version":""#,
                r#""channel":"1","sub_channel":"2","version":""#,
            ),
        )
        .unwrap();
        assert!(client.inspect(path).unwrap_err().contains("does not match"));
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
        assert!(!events.is_empty());
    }
    #[test]
    fn event_tail_preserves_partial_lines_and_schema() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.jsonl");
        let mut writer = std::fs::File::create(&path).unwrap();
        let event = LauncherEvent::Verification {
            issues: 3,
            repaired: false,
        };
        let json = serde_json::to_string(&LauncherEventRecord::new(event.clone())).unwrap();
        let mut tail = EventTail::default();
        let mut observations = Vec::new();
        writer.write_all(&json.as_bytes()[..15]).unwrap();
        tail.poll(&path, &mut |e| observations.push(e));
        assert!(observations.is_empty());
        writer.write_all(&json.as_bytes()[15..]).unwrap();
        writer.write_all(b"\n").unwrap();
        let other = LauncherEventRecord {
            schema_version: 666,
            event: event.clone(),
        };
        writeln!(&mut writer, "{}", serde_json::to_string(&other).unwrap()).unwrap();
        tail.poll(&path, &mut |e| observations.push(e));
        assert_eq!(observations, vec![event.clone()]);
        writer.write_all(&vec![b'x'; 257 * 1024]).unwrap();
        tail.poll(&path, &mut |e| observations.push(e));
        writer.write_all(json.as_bytes()).unwrap();
        writer.write_all(b"\n").unwrap(); // oversized record suffix must not decode
        writer.write_all(json.as_bytes()).unwrap(); // final line may omit LF
        tail.poll(&path, &mut |e| observations.push(e));
        tail.finish(&mut |e| observations.push(e));
        assert_eq!(observations, vec![event.clone(), event]);
    }
    #[test]
    fn cancelled_read_never_spawns_cli() {
        let token = AtomicBool::new(true);
        let error = run_cancellable(
            Path::new("never-start-this-cli"),
            &[],
            Duration::from_secs(1),
            &token,
        )
        .unwrap_err();
        assert_eq!(error, "Inspection superseded");
    }
    #[cfg(unix)]
    #[test]
    fn fake_process_emits_typed_sidecar_and_exits() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("fake-cli");
        let sidecar = dir.path().join("event.jsonl");
        let record = LauncherEventRecord::new(LauncherEvent::Verification {
            issues: 2,
            repaired: false,
        });
        let script=format!("#!/bin/sh\nset -eu\ntest \"$1\" = verify\ntest \"$2\" = --events-out\nprintf '%s\\n' '{}' > \"$3\"\nprintf '%s\\n' 'fake CLI complete'\n",serde_json::to_string(&record).unwrap());
        std::fs::write(&exe, script).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut captured = Vec::new();
        let result = run_observed(
            &exe,
            &[
                "verify".into(),
                "--events-out".into(),
                sidecar.as_os_str().to_owned(),
            ],
            Some(Duration::from_secs(5)),
            Some((&sidecar, &mut |e| captured.push(e))),
        )
        .unwrap();
        assert!(result.contains("fake CLI complete"));
        assert_eq!(captured, vec![record.event]);
    }
}
