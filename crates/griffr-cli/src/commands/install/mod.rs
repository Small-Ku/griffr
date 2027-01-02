use std::path::PathBuf;

use anyhow::Result;
use griffr_runtime::commands::{install_game, InstallOptions};

use crate::target::RemoteTarget;
use crate::{GlobalOptions, InstallTargetOverrideArgs};

#[allow(clippy::too_many_arguments)]
pub async fn install(
    target: RemoteTarget,
    overrides: InstallTargetOverrideArgs,
    install_path: PathBuf,
    force: bool,
    reuse_paths: Vec<PathBuf>,
    force_copy: bool,
    opts: GlobalOptions,
) -> Result<()> {
    super::run_operation(opts, ("install", "install.download"), async move |ctx| {
        install_game(
            target,
            install_path,
            InstallOptions {
                overrides: crate::commands::update::to_runtime_overrides(overrides),
                force,
                reuse_paths,
                force_copy,
            },
            ctx,
        )
        .await
    })
    .await
}
