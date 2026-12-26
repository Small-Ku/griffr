use anyhow::Result;
use griffr_runtime::commands::BatchOptions as RuntimeBatch;

use crate::GlobalOptions;

pub async fn update(
    paths: Vec<std::path::PathBuf>,
    overrides: crate::InstallTargetOverrideArgs,
    reuse_paths: Vec<std::path::PathBuf>,
    force_copy: bool,
    stage_dir: Option<std::path::PathBuf>,
    require_staged: bool,
    batch: crate::BatchArgs,
    patch_options: griffr_runtime::PatchApplyOptions,
    opts: GlobalOptions,
) -> Result<()> {
    let batch_rt = RuntimeBatch {
        jobs: batch.jobs,
        fail_fast: batch.fail_fast,
        keep_going: batch.keep_going,
    };
    let overrides_rt = to_runtime_overrides(overrides);
    super::run_operation(opts, ("update", "update.download"), async move |ctx| {
        griffr_runtime::commands::update_installations(
            paths,
            overrides_rt,
            reuse_paths,
            force_copy,
            stage_dir,
            require_staged,
            batch_rt,
            patch_options,
            ctx,
        )
        .await
    })
    .await
}

pub(crate) fn to_runtime_overrides(
    overrides: crate::InstallTargetOverrideArgs,
) -> griffr_runtime::commands::InstallTargetOverrideArgs {
    griffr_runtime::commands::InstallTargetOverrideArgs {
        api: griffr_hypergryph_api::ApiTargetOverrides {
            gateway: overrides.api.gateway,
            game_appcode: overrides.api.game_appcode,
            launcher_appcode: overrides.api.launcher_appcode,
        },
        exe_name: overrides.exe_name,
        data_root: overrides.data_root,
    }
}
