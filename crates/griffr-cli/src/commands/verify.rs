use anyhow::Result;

use crate::target::RemoteTarget;
use crate::{GlobalOptions, VerifyScopeArg};

pub async fn verify(
    paths: Vec<std::path::PathBuf>,
    remote_override: Option<RemoteTarget>,
    overrides: crate::InstallTargetOverrideArgs,
    skip_local_detect: bool,
    repair: bool,
    reuse_paths: Vec<std::path::PathBuf>,
    force_copy: bool,
    relink_reuse: bool,
    scope: Option<VerifyScopeArg>,
    batch: crate::BatchArgs,
    opts: GlobalOptions,
) -> Result<()> {
    let batch_rt = griffr_runtime::commands::BatchOptions {
        jobs: batch.jobs,
        fail_fast: batch.fail_fast,
        keep_going: batch.keep_going,
    };
    super::run_operation(opts, ("verify", "repair.download"), async move |ctx| {
        griffr_runtime::commands::verify_installations(
            paths,
            remote_override,
            super::update::to_runtime_overrides(overrides),
            skip_local_detect,
            repair,
            reuse_paths,
            force_copy,
            relink_reuse,
            scope.map(Into::into),
            batch_rt,
            ctx,
        )
        .await
    })
    .await
}
