//! In-process launcher client backed directly by `griffr-runtime` and provider APIs.
use griffr_core::{GameTarget, LaunchRecovery, LaunchState, LauncherEvent};
pub use griffr_runtime::LocalInstallInfo as Local;
use griffr_runtime::{CatalogArtwork, LauncherMedia, MediaLocale};
#[cfg(feature = "fixture")]
use std::time::Instant;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub fn format_channel_label(
    backend: &str,
    region: Option<&str>,
    channel: Option<&str>,
    sub_channel: Option<&str>,
) -> String {
    use griffr_core::ChannelId;
    if backend == "yostar" {
        return match region.map(str::trim).filter(|s| !s.is_empty()) {
            Some(region) => format!("Yostar · {}", region.to_ascii_uppercase()),
            None => "Yostar".into(),
        };
    }
    if channel == Some(ChannelId::SG_OFFICIAL.as_str()) {
        if sub_channel == Some(ChannelId::EPIC.as_str()) {
            return "Gryphline · Epic Games".into();
        }
        if sub_channel == Some(ChannelId::GOOGLE_PLAY.as_str()) {
            return "Gryphline · Google Play".into();
        }
        if sub_channel.is_none() || sub_channel == channel {
            return "Gryphline".into();
        }
    }
    if channel == Some(ChannelId::BILIBILI.as_str())
        && (sub_channel.is_none() || sub_channel == channel)
    {
        return "Bilibili".into();
    }
    if channel == Some(ChannelId::CN_OFFICIAL.as_str())
        && (sub_channel.is_none() || sub_channel == channel)
    {
        return "Hypergryph".into();
    }
    format!("{}/{}", channel.unwrap_or("?"), sub_channel.unwrap_or("?"))
}

pub fn target_channel_label(target: &GameTarget) -> String {
    match target {
        GameTarget::Yostar { region, .. } => {
            format_channel_label("yostar", Some(&region.to_string()), None, None)
        }
        GameTarget::Hypergryph {
            region, channels, ..
        } => format_channel_label(
            "hypergryph",
            Some(&region.to_string()),
            Some(channels.channel().as_str()),
            Some(channels.sub_channel().as_str()),
        ),
    }
}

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
    /// Official publisher/channel label for launcher chrome without CLI region aliases.
    fn display_channel(&self) -> String {
        format_channel_label(
            &self.backend,
            self.region.as_deref(),
            self.channel.as_deref(),
            self.sub_channel.as_deref(),
        )
    }
    fn identity(&self) -> String {
        let label = self.display_channel();
        match (self.channel.as_deref(), self.sub_channel.as_deref()) {
            (Some(channel), sub) if label != format!("{channel}/{}", sub.unwrap_or("?")) => {
                format!("{label} ({channel}/{})", sub.unwrap_or("?"))
            }
            (Some(channel), sub) => format!("channel {channel}/{}", sub.unwrap_or("?")),
            (None, _) => label,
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
        let game_id = griffr_core::GameId::new(game);
        let cached = crate::library::cache_dir()
            .map(|dir| dir.join("launcher-icons"))
            .and_then(|cache| {
                block_on(griffr_runtime::fetch_game_icon(
                    &game_id,
                    &cache,
                    self.is_fixture(),
                ))
                .ok()
                .map(|icon| icon.path)
            });
        #[cfg(any(test, feature = "fixture"))]
        if self.is_fixture() {
            return cached.or_else(|| Self::fixture_game_icon(&game_id));
        }
        cached
    }

    pub fn local(&self, path: &Path) -> Result<Local, String> {
        if self.is_fixture() {
            return fixture_local(path).ok_or_else(|| "Unknown fixture".into());
        }
        block_on(griffr_runtime::inspect_local(path)).map(|report| report.local)
    }

    pub fn media(&self, target: &GameTarget, locale: MediaLocale) -> LauncherMedia {
        #[cfg(any(test, feature = "fixture"))]
        if self.is_fixture() {
            return Self::fixture_media(target, locale).unwrap_or_default();
        }
        let Some(cache) = crate::library::cache_dir() else {
            return LauncherMedia::default();
        };
        block_on(griffr_runtime::fetch_launcher_media(
            target,
            locale,
            &cache.join("launcher-media"),
        ))
        .unwrap_or_default()
    }

    #[cfg(any(test, feature = "fixture"))]
    fn read_verified_theme_image(
        path: PathBuf,
        max_bytes: u64,
        check_header: impl FnOnce(&[u8]) -> bool,
    ) -> Option<PathBuf> {
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.file_type().is_file() || meta.len() > max_bytes {
            return None;
        }
        let header = std::fs::read(&path).ok()?;
        check_header(&header).then_some(path)
    }

    #[cfg(any(test, feature = "fixture"))]
    fn read_verified_theme_webp(path: PathBuf) -> Option<PathBuf> {
        Self::read_verified_theme_image(path, 16 * 1024 * 1024, |header| {
            header.len() >= 12 && header.starts_with(b"RIFF") && &header[8..12] == b"WEBP"
        })
    }

    #[cfg(any(test, feature = "fixture"))]
    fn read_verified_theme_png(path: PathBuf) -> Option<PathBuf> {
        Self::read_verified_theme_image(path, 256 * 1024, |header| {
            header.starts_with(b"\x89PNG\r\n\x1a\n")
        })
    }

    #[cfg(any(test, feature = "fixture"))]
    fn fixture_game_icon(game: &griffr_core::GameId) -> Option<PathBuf> {
        let theme_dir = Self::fixture_theme_dir(game)?;
        // Use the clean official icon so the rail's channel_badge never double-badges.
        Self::read_verified_theme_png(
            theme_dir
                .join("channel")
                .join("official")
                .join("game_icon.png"),
        )
    }

    #[cfg(any(test, feature = "fixture"))]
    fn fixture_theme_dir(game: &griffr_core::GameId) -> Option<PathBuf> {
        let theme = match game.as_str() {
            "arknights" | "endfield" => game.as_str(),
            _ => return None,
        };
        let root = PathBuf::from(std::env::var_os("GRIFFR_FIXTURE_ORIGINAL_THEME_DIR")?);
        Some(root.join("web").join("theme").join(theme))
    }

    #[cfg(any(test, feature = "fixture"))]
    fn fixture_media(target: &GameTarget, locale: MediaLocale) -> Option<LauncherMedia> {
        let dir = std::env::var_os("GRIFFR_FIXTURE_MEDIA_DIR").map(PathBuf::from);
        match target {
            GameTarget::Hypergryph {
                game,
                region,
                channels,
            } => {
                let mut media = dir
                    .as_deref()
                    .and_then(|dir| {
                        let language = locale.media_request_language(*region)?;
                        let file = format!(
                            "{game}-{region}-{}-{}-{language}.json",
                            channels.channel(),
                            channels.sub_channel(),
                        );
                        let bytes = std::fs::read(dir.join(file)).ok()?;
                        griffr_runtime::launcher_media_from_batch_bytes(target, locale, &bytes, dir)
                            .ok()
                    })
                    .unwrap_or_default();
                if media.background.is_none() {
                    if let Some(theme_dir) = Self::fixture_theme_dir(game) {
                        media.background = Self::read_verified_theme_webp(
                            theme_dir.join("default_background.webp"),
                        );
                    }
                }
                (media.background.is_some() || !media.banners.is_empty() || !media.news.is_empty())
                    .then_some(media)
            }
            GameTarget::Yostar { game, region } if game.as_str() == "arknights" => {
                let yostar_dir = dir?.join("yostar");
                let bytes =
                    std::fs::read(yostar_dir.join(format!("arknights-{region}.json"))).ok()?;
                griffr_runtime::launcher_media_from_yostar_bytes(&bytes, &yostar_dir).ok()
            }
            GameTarget::Yostar { .. } => None,
        }
    }

    pub fn catalog_artwork(&self, target: &GameTarget, locale: MediaLocale) -> CatalogArtwork {
        #[cfg(any(test, feature = "fixture"))]
        if self.is_fixture() {
            return Self::fixture_catalog_artwork(target, locale).unwrap_or_default();
        }
        let Some(cache) = crate::library::cache_dir() else {
            return CatalogArtwork::default();
        };
        block_on(griffr_runtime::fetch_catalog_artwork(
            target,
            locale,
            &cache.join("launcher-catalog-media"),
        ))
        .unwrap_or_default()
    }

    #[cfg(any(test, feature = "fixture"))]
    fn fixture_catalog_artwork(target: &GameTarget, locale: MediaLocale) -> Option<CatalogArtwork> {
        let mut artwork = match (
            std::env::var_os("GRIFFR_FIXTURE_MEDIA_DIR").map(PathBuf::from),
            target,
        ) {
            (
                Some(dir),
                GameTarget::Hypergryph {
                    game,
                    region,
                    channels,
                },
            ) => locale
                .media_request_language(*region)
                .and_then(|language| {
                    let file = format!(
                        "{game}-{region}-{}-{}-{language}-game-image.json",
                        channels.channel(),
                        channels.sub_channel(),
                    );
                    std::fs::read(dir.join(file)).ok()
                })
                .and_then(|bytes| {
                    griffr_runtime::catalog_artwork_from_batch_bytes(target, &bytes, &dir).ok()
                })
                .unwrap_or_default(),
            _ => CatalogArtwork::default(),
        };
        if let Some(theme_dir) = Self::fixture_theme_dir(target.game()) {
            if artwork.background.is_none() {
                artwork.background =
                    Self::read_verified_theme_webp(theme_dir.join("background.webp"));
            }
            if artwork.cover.is_none() {
                let candidates: &[&str] = match locale {
                    MediaLocale::TraditionalChinese => &["zh-tw", "zh-cn", "en-us"],
                    MediaLocale::SimplifiedChinese => &["zh-cn", "en-us"],
                    MediaLocale::English => &["en-us", "zh-cn"],
                };
                artwork.cover = candidates.iter().find_map(|lang| {
                    Self::read_verified_theme_webp(
                        theme_dir.join("lang").join(lang).join("cover.webp"),
                    )
                });
            }
        }
        (artwork.background.is_some() || artwork.cover.is_some()).then_some(artwork)
    }

    pub fn install_job(
        &self,
        target: GameTarget,
        path: PathBuf,
        observe: impl FnMut(LauncherEvent),
    ) -> Result<String, String> {
        if self.is_fixture() {
            return Err("Installation is disabled in fixture mode".into());
        }
        run_operation(observe, move |ctx| {
            block_on(async move {
                griffr_runtime::commands::install_game(target, path, Default::default(), ctx)
                    .await?;
                Ok("Install finished".into())
            })
        })
    }

    pub fn execute(&self, action: Action, path: &Path) -> Result<String, String> {
        let snap = self.inspect(path)?;
        self.execute_job(action, &snap, |_| {})
    }

    pub fn execute_job(
        &self,
        action: Action,
        snapshot: &Snapshot,
        observe: impl FnMut(LauncherEvent),
    ) -> Result<String, String> {
        let path = &snapshot.local.path;
        #[cfg(any(test, feature = "fixture"))]
        if let Self::Fixture(done) = self {
            let mut observe = observe;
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

        use griffr_runtime::commands::BatchOptions;
        let overrides = griffr_runtime::commands::InstallTargetOverrideArgs::default();
        let batch = BatchOptions::default();
        let path_buf = path.clone();
        run_operation(observe, move |mut ctx| {
            block_on(async move {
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
            })
        })
    }
}

fn run_operation(
    mut observe: impl FnMut(LauncherEvent),
    operation: impl FnOnce(griffr_runtime::commands::OperationContext) -> Result<String, String> + Send,
) -> Result<String, String> {
    use griffr_runtime::{commands::EventSender, ProgressSender};

    let (progress_tx, progress_rx) = ProgressSender::channel();
    let (event_tx, event_rx) = EventSender::channel();
    let ctx = griffr_runtime::commands::OperationContext {
        dry_run: false,
        progress: progress_tx,
        events: event_tx,
        ..Default::default()
    };
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let result = operation(ctx);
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
                    return Err("Operation worker stopped".into());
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
    fn local_identity_display_uses_publisher_and_channel_identity() {
        use griffr_core::{ChannelId, ChannelPair, GameId, RegionId};

        let local = |backend: &str, region: &str, channel: Option<&str>, sub: Option<&str>| Local {
            path: PathBuf::from("D:/Games/Test"),
            backend: backend.into(),
            region: Some(region.into()),
            channel: channel.map(str::to_owned),
            sub_channel: sub.map(str::to_owned),
            version: Some("1.0.0".into()),
            game: Some("arknights".into()),
        };

        let bilibili = local("hypergryph", "cn", Some("2"), Some("2"));
        assert_eq!(bilibili.identity(), "Bilibili (2/2)");
        assert_eq!(bilibili.display_channel(), "Bilibili");

        let hypergryph = local("hypergryph", "cn", Some("1"), Some("1"));
        assert_eq!(hypergryph.identity(), "Hypergryph (1/1)");
        assert_eq!(hypergryph.display_channel(), "Hypergryph");

        let gryphline = local("hypergryph", "sg", Some("6"), Some("6"));
        assert_eq!(gryphline.identity(), "Gryphline (6/6)");
        assert_eq!(gryphline.display_channel(), "Gryphline");

        let epic = local("hypergryph", "sg", Some("6"), Some("801"));
        assert_eq!(epic.identity(), "Gryphline · Epic Games (6/801)");
        assert_eq!(epic.display_channel(), "Gryphline · Epic Games");

        let gplay = local("hypergryph", "sg", Some("6"), Some("802"));
        assert_eq!(gplay.identity(), "Gryphline · Google Play (6/802)");
        assert_eq!(gplay.display_channel(), "Gryphline · Google Play");

        let yostar_en = local("yostar", "en", None, None);
        assert_eq!(yostar_en.identity(), "Yostar · EN");
        assert_eq!(yostar_en.display_channel(), "Yostar · EN");
        assert_eq!(
            local("yostar", "jp", None, None).display_channel(),
            "Yostar · JP"
        );
        assert_eq!(
            local("yostar", "kr", None, None).display_channel(),
            "Yostar · KR"
        );

        let unknown = local("hypergryph", "cn", Some("99"), Some("99"));
        assert_eq!(unknown.identity(), "channel 99/99");
        assert_eq!(unknown.display_channel(), "99/99");

        let unknown_sub = local("hypergryph", "cn", Some("2"), Some("99"));
        assert_eq!(unknown_sub.display_channel(), "2/99");

        let targets = [
            (
                GameTarget::hypergryph(
                    GameId::ARKNIGHTS,
                    RegionId::Cn,
                    ChannelPair::new(ChannelId::CN_OFFICIAL, None),
                )
                .unwrap(),
                "Hypergryph",
            ),
            (
                GameTarget::hypergryph(
                    GameId::ARKNIGHTS,
                    RegionId::Cn,
                    ChannelPair::new(ChannelId::BILIBILI, None),
                )
                .unwrap(),
                "Bilibili",
            ),
            (
                GameTarget::yostar(GameId::ARKNIGHTS, RegionId::En).unwrap(),
                "Yostar · EN",
            ),
            (
                GameTarget::yostar(GameId::ARKNIGHTS, RegionId::Jp).unwrap(),
                "Yostar · JP",
            ),
            (
                GameTarget::yostar(GameId::ARKNIGHTS, RegionId::Kr).unwrap(),
                "Yostar · KR",
            ),
            (
                GameTarget::hypergryph(
                    GameId::ENDFIELD,
                    RegionId::Sg,
                    ChannelPair::new(ChannelId::SG_OFFICIAL, Some(ChannelId::SG_OFFICIAL)),
                )
                .unwrap(),
                "Gryphline",
            ),
            (
                GameTarget::hypergryph(
                    GameId::ENDFIELD,
                    RegionId::Sg,
                    ChannelPair::new(ChannelId::SG_OFFICIAL, Some(ChannelId::EPIC)),
                )
                .unwrap(),
                "Gryphline · Epic Games",
            ),
            (
                GameTarget::hypergryph(
                    GameId::ENDFIELD,
                    RegionId::Sg,
                    ChannelPair::new(ChannelId::SG_OFFICIAL, Some(ChannelId::GOOGLE_PLAY)),
                )
                .unwrap(),
                "Gryphline · Google Play",
            ),
        ];
        for (target, expected) in targets {
            let label = target_channel_label(&target);
            assert_eq!(label, expected);
            for forbidden in ["CN", "Global", "China", "中國", "中国", "全球"] {
                assert!(
                    !label.contains(forbidden),
                    "target label {label:?} leaked forbidden alias {forbidden:?}"
                );
            }
        }
    }

    #[test]
    fn fixture_theme_icon_reads_verified_official_png_only() {
        let dir = tempfile::tempdir().unwrap();
        let icon_dir = dir
            .path()
            .join("web")
            .join("theme")
            .join("arknights")
            .join("channel")
            .join("official");
        std::fs::create_dir_all(&icon_dir).unwrap();
        let icon_path = icon_dir.join("game_icon.png");

        std::fs::write(&icon_path, b"not-a-png").unwrap();
        assert!(Client::read_verified_theme_png(icon_path.clone()).is_none());

        std::fs::write(&icon_path, b"\x89PNG\r\n\x1a\nvalid").unwrap();
        assert_eq!(
            Client::read_verified_theme_png(icon_path.clone()).as_deref(),
            Some(icon_path.as_path())
        );

        let oversized = [b"\x89PNG\r\n\x1a\n".as_slice(), &vec![0u8; 256 * 1024]].concat();
        std::fs::write(&icon_path, oversized).unwrap();
        assert!(Client::read_verified_theme_png(icon_path).is_none());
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
