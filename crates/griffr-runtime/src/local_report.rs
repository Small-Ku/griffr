//! Canonical local install identity, remote release query, and launch preflight.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use griffr_core::{BackendKind, ChannelPair, GameTarget, LaunchRecovery, LaunchState};
use griffr_hypergryph_api::client::ApiClient;
use serde::{Deserialize, Serialize};

use crate::task_pool::TaskPoolRunner;
use crate::{
    available_space, check_yostar_file_metadata_with_pool, detect_local_install,
    ensure_install_ready, get_patch_recovery_state, read_install_change, InstallChangeKind,
    Launcher, LocalInstall, PatchRecoveryState, ProgressSender,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalInstallInfo {
    pub path: PathBuf,
    pub backend: String,
    pub version: Option<String>,
    pub region: Option<String>,
    pub channel: Option<String>,
    pub sub_channel: Option<String>,
    pub game: Option<String>,
}

impl LocalInstallInfo {
    pub fn from_install(local: &LocalInstall) -> Self {
        if let Some(config) = local.hypergryph_config() {
            Self {
                path: local.install_path.clone(),
                backend: "hypergryph".into(),
                version: local.version().map(str::to_owned),
                region: config.region().map(str::to_owned),
                channel: config.channel().map(str::to_owned),
                sub_channel: config.sub_channel().map(str::to_owned),
                game: local.game_id.as_ref().map(ToString::to_string),
            }
        } else {
            let yostar = local.yostar_metadata().expect("known local backend");
            Self {
                path: local.install_path.clone(),
                backend: "yostar".into(),
                version: Some(yostar.version().to_owned()),
                region: Some(yostar.region().to_string()),
                channel: None,
                sub_channel: None,
                game: local.game_id.as_ref().map(ToString::to_string),
            }
        }
    }

    pub fn target(&self) -> Result<GameTarget> {
        let game: griffr_core::GameId = self
            .game
            .as_deref()
            .context("Local install game is not recognized")?
            .parse()?;
        let region: griffr_core::RegionId = self
            .region
            .as_deref()
            .context("Local install region is missing")?
            .parse()?;
        match region.backend() {
            BackendKind::Hypergryph => Ok(GameTarget::hypergryph(
                game,
                region,
                ChannelPair::parse(region, self.channel.clone(), self.sub_channel.clone())?,
            )?),
            BackendKind::Yostar => Ok(GameTarget::yostar(game, region)?),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteReleaseInfo {
    pub backend: String,
    pub game: String,
    pub region: String,
    pub channel: String,
    pub sub_channel: String,
    pub version: String,
}

impl RemoteReleaseInfo {
    pub fn matches_local(&self, local: &LocalInstallInfo) -> bool {
        self.backend == local.backend
            && local.game.as_ref().is_some_and(|game| *game == self.game)
            && local.region.as_ref().is_none_or(|r| *r == self.region)
            && local
                .channel
                .as_ref()
                .is_none_or(|c| self.channel.is_empty() || *c == self.channel)
            && local
                .sub_channel
                .as_ref()
                .is_none_or(|c| self.sub_channel.is_empty() || *c == self.sub_channel)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallSnapshot {
    pub local: LocalInstallInfo,
    pub launch_state: LaunchState,
}

pub async fn inspect_local(path: &Path) -> Result<InstallSnapshot> {
    let local = detect_local_install(path).await?;
    let launch_state = compute_launch_state(&local);
    Ok(InstallSnapshot {
        local: LocalInstallInfo::from_install(&local),
        launch_state,
    })
}

pub fn compute_launch_state(local: &LocalInstall) -> LaunchState {
    let available_install_bytes = available_space(&local.install_path).ok().flatten();
    let (recovery, pending_target) = match read_install_change(&local.install_path) {
        Ok(None) => (LaunchRecovery::None, None),
        Ok(Some(change)) => {
            let matching_target = local
                .game_id
                .clone()
                .zip(local.region_id)
                .and_then(|(game, region)| {
                    GameTarget::from_detected(game, region, local.channel_id.clone()).ok()
                })
                .is_some_and(|target| change.matches_install(&target));
            let recovery = if !matching_target {
                LaunchRecovery::NeedsAttention
            } else {
                match change.kind {
                    InstallChangeKind::Repair => LaunchRecovery::ResumeRepair,
                    InstallChangeKind::Install => LaunchRecovery::NeedsAttention,
                    InstallChangeKind::Update => {
                        match get_patch_recovery_state(&local.install_path, None) {
                            Ok(
                                PatchRecoveryState::ExtractedReady
                                | PatchRecoveryState::DeletePending,
                            ) => LaunchRecovery::ResumePatch,
                            Ok(
                                PatchRecoveryState::Idle
                                | PatchRecoveryState::ArchiveReady { .. }
                                | PatchRecoveryState::ExtractedMissing { .. },
                            ) => LaunchRecovery::ResumeUpdate,
                            Ok(PatchRecoveryState::Inconsistent { .. }) | Err(_) => {
                                LaunchRecovery::NeedsAttention
                            }
                        }
                    }
                }
            };
            (recovery, Some(change.target_version))
        }
        Err(_) => (LaunchRecovery::NeedsAttention, None),
    };
    LaunchState {
        recovery,
        pending_target,
        available_install_bytes,
    }
}

pub async fn query_remote_release(target: &GameTarget) -> Result<RemoteReleaseInfo> {
    match target {
        GameTarget::Yostar { game, region } => {
            let client = griffr_yostar_api::YostarApiClient::arknights(*region)?;
            let release = client.latest_release().await?;
            Ok(RemoteReleaseInfo {
                backend: "yostar".into(),
                game: game.to_string(),
                region: region.to_string(),
                channel: String::new(),
                sub_channel: String::new(),
                version: release.config.game_latest_version,
            })
        }
        GameTarget::Hypergryph {
            game,
            region,
            channels,
        } => {
            let api_target = griffr_hypergryph_api::resolve_api_target(
                game,
                *region,
                channels,
                &Default::default(),
            )?;
            let info = ApiClient::new()?.get_latest_game(&api_target, None).await?;
            Ok(RemoteReleaseInfo {
                backend: "hypergryph".into(),
                game: game.to_string(),
                region: region.to_string(),
                channel: channels.channel().to_string(),
                sub_channel: channels.sub_channel().to_string(),
                version: info.version,
            })
        }
    }
}

pub struct LaunchPlan {
    pub exe_path: PathBuf,
    launcher: Launcher,
}

/// Validate install identity, transaction readiness, and game files without
/// starting a process. Shared by CLI `launch --dry-run` and GUI preflight.
pub async fn prepare_launch(
    path: &Path,
    task_pool_config: crate::task_pool::TaskPoolConfig,
) -> Result<LaunchPlan> {
    let local = detect_local_install(path).await?;
    ensure_install_ready(&local.install_path)?;
    let game_id = local.require_known_game()?;
    if let Some(metadata) = local.yostar_metadata() {
        let mut runner = TaskPoolRunner::new(task_pool_config)?;
        let summary = check_yostar_file_metadata_with_pool(
            &local.install_path,
            &metadata.manifest.as_content_manifest(""),
            &mut runner,
            ProgressSender::disabled(),
        )
        .await
        .context("YoStar launch preflight failed")?;
        if !summary.issues.is_empty() {
            anyhow::bail!(
                "YoStar launch preflight found {} missing/wrong-size file(s); run verify --repair first",
                summary.issues.len()
            );
        }
    }
    let launcher = if let Some(metadata) = local.yostar_metadata() {
        Launcher::from_executable(
            game_id,
            metadata
                .executable_relative_path()
                .context("Invalid YoStar launcher executable metadata")?,
            &local.install_path,
        )
        .with_args(metadata.config.params.clone())
    } else {
        let region_id = local.require_known_region()?;
        let channel_id = local.require_known_channel()?;
        let install_target = griffr_hypergryph_api::resolve_install_target(
            &game_id,
            region_id,
            &channel_id,
            &Default::default(),
        )?;
        Launcher::new(game_id, install_target, &local.install_path)
    };
    let exe_path = launcher.game_exe_path()?;
    match compio::fs::metadata(&exe_path).await {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => anyhow::bail!("Program path is not a file: {}", exe_path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!("Program file not found: {}", exe_path.display());
        }
        Err(err) => return Err(err.into()),
    }
    Ok(LaunchPlan { exe_path, launcher })
}

impl LaunchPlan {
    #[cfg(not(windows))]
    pub fn with_wine_config(mut self, config: crate::WineConfig) -> Self {
        self.launcher = self.launcher.with_wine_config(config);
        self
    }
    pub fn is_game_running(&self) -> bool {
        self.launcher.is_game_running()
    }
    pub async fn stop_game(&self) -> Result<()> {
        self.launcher.stop_game().await.map_err(anyhow::Error::from)
    }
    /// Spawn the game process directly; never restart the GUI executable for elevation.
    pub async fn start(&self) -> anyhow::Result<std::process::Child> {
        Ok(self.launcher.launch().await?)
    }
}
