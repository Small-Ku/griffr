use std::path::PathBuf;

use anyhow::Result;

use crate::{GlobalOptions, InstallTargetOverrideArgs};

pub async fn check(
    path: PathBuf,
    overrides: InstallTargetOverrideArgs,
    opts: GlobalOptions,
) -> Result<()> {
    super::run_operation(
        opts,
        ("predownload", "predownload.download"),
        async move |ctx| {
            griffr_runtime::commands::predownload_check(
                path,
                super::update::to_runtime_overrides(overrides),
                ctx,
            )
            .await
        },
    )
    .await
}

pub async fn fetch(
    path: PathBuf,
    overrides: InstallTargetOverrideArgs,
    output_dir: Option<PathBuf>,
    opts: GlobalOptions,
) -> Result<()> {
    super::run_operation(
        opts,
        ("predownload", "predownload.download"),
        async move |ctx| {
            griffr_runtime::commands::predownload_fetch(
                path,
                super::update::to_runtime_overrides(overrides),
                output_dir,
                ctx,
            )
            .await
        },
    )
    .await
}

pub async fn resume(path: PathBuf, opts: GlobalOptions) -> Result<()> {
    super::run_operation(opts, ("recover", "recover.download"), async move |ctx| {
        griffr_runtime::commands::predownload_resume(path, ctx).await
    })
    .await
}
