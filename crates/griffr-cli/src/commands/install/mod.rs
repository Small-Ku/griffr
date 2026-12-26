mod run;

use std::path::PathBuf;

use anyhow::Result;
use griffr_runtime::{
    install_has_entries, read_install_change, InstallChangeKind, InstallWriteLock,
};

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
    let _write_lock = if opts.is_dry_run() {
        None
    } else {
        Some(InstallWriteLock::acquire(&install_path).await?)
    };
    let pending_change = read_install_change(&install_path)?;
    let can_resume_install = pending_change
        .as_ref()
        .is_some_and(|state| state.kind == InstallChangeKind::Install);
    let install_path_had_entries = install_has_entries(&install_path).await?;
    if install_path_had_entries && !force && !can_resume_install {
        anyhow::bail!(
            "Install path is not empty: {} (pass --force to reuse it)",
            install_path.display()
        );
    }

    match target {
        RemoteTarget::Hypergryph {
            game,
            region,
            channels,
        } => {
            run::install_hypergryph(
                game,
                region,
                channels,
                overrides,
                install_path,
                install_path_had_entries,
                reuse_paths,
                force_copy,
                opts,
            )
            .await
        }
        RemoteTarget::Yostar { game, region } => {
            super::run_operation(opts, ("install", "install.download"), async move |ctx| {
                griffr_runtime::commands::yostar::install(
                    game,
                    region,
                    install_path,
                    install_path_had_entries,
                    reuse_paths,
                    force_copy,
                    crate::commands::update::to_runtime_overrides(overrides),
                    ctx,
                )
                .await
            })
            .await
        }
    }
}
