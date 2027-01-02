use std::path::PathBuf;

use anyhow::{Context, Result};
use griffr_runtime::admin::{ensure_admin, is_running_as_admin};

use crate::{ui, GlobalOptions};

pub async fn launch(
    path: PathBuf,
    force: bool,
    wine: Option<PathBuf>,
    wine_prefix: Option<PathBuf>,
    opts: GlobalOptions,
) -> Result<()> {
    #[cfg(windows)]
    if wine.is_some() || wine_prefix.is_some() {
        anyhow::bail!("--wine and --wine-prefix are only supported on non-Windows hosts");
    }
    #[cfg(not(windows))]
    let plan = {
        let mut config = griffr_runtime::WineConfig::from_environment();
        if let Some(runner) = wine {
            config.runner = runner;
        }
        if let Some(prefix) = wine_prefix {
            config.prefix = Some(prefix);
        }
        ui::print_info(format!("Wine runner: {}", config.runner.display()));
        if let Some(prefix) = config.effective_prefix() {
            ui::print_info(format!("Wine prefix: {}", prefix.display()));
        }
        griffr_runtime::prepare_launch(&path, opts.task_pool_config())
            .await?
            .with_wine_config(config)
    };
    #[cfg(windows)]
    let plan = griffr_runtime::prepare_launch(&path, opts.task_pool_config()).await?;

    if opts.is_dry_run() {
        opts.dry_run(format!("Would launch {}", plan.exe_path.display()));
        return Ok(());
    }
    let game_running = plan.is_game_running();
    if game_running && !force {
        anyhow::bail!("Game process already running at {}", path.display());
    }
    if !is_running_as_admin() {
        ensure_admin().context("Failed to get administrator rights")?;
    }
    if game_running {
        ui::print_info("A game process is running; stop it because --force is set");
        plan.stop_game().await?;
    }
    let _child = plan.start().await?;
    ui::print_success("Game process started");
    Ok(())
}
