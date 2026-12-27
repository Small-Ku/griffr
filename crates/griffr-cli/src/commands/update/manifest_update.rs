use std::path::PathBuf;

use anyhow::{Context, Result};
use griffr_hypergryph_api::types::{GameFileEntry, GetLatestGameResponse};
use griffr_runtime::task_pool::{InstallPayloadWriteMode, TaskPoolRunner};
use griffr_runtime::{
    ensure_manifest_delta_with_pool, is_launcher_metadata_path, is_resource_baseline_path,
    ContentPlan, FileMaterializationConfig, LocalInstall, ProgressLane,
};

use crate::progress::CountAndByteProgress;
use crate::ui;
use crate::GlobalOptions;

#[allow(clippy::too_many_arguments)]
pub(super) async fn update_via_manifest(
    local: &LocalInstall,
    version_info: &GetLatestGameResponse,
    content_plan: &ContentPlan,
    source_roots: &[PathBuf],
    committed_baseline: Option<&[GameFileEntry]>,
    force_copy: bool,
    opts: &GlobalOptions,
    task_pool_runner: &mut TaskPoolRunner,
) -> Result<()> {
    let pkg = version_info
        .pkg
        .as_ref()
        .context("No full package information available for manifest update")?;
    let target_manifest = content_plan.core_game_entries();
    let committed_baseline = committed_baseline.map(|entries| {
        entries
            .iter()
            .filter(|entry| {
                !is_launcher_metadata_path(&entry.path) && !is_resource_baseline_path(&entry.path)
            })
            .cloned()
            .collect::<Vec<_>>()
    });
    opts.verbose(format!(
        "Applying manifest update with {} compatible reuse source(s)",
        source_roots.len()
    ));

    let ensure_progress = CountAndByteProgress::new(
        "update.ensure_files",
        "update.ensure_files.download",
        opts.verbose,
    );
    let ensure_session = ensure_progress.start(
        ProgressLane::FILE_ENSURE_VERIFY,
        ProgressLane::FILE_ENSURE_DOWNLOAD,
    );
    let ensured = ensure_manifest_delta_with_pool(
        &local.install_path,
        &pkg.file_path,
        committed_baseline.as_deref(),
        &target_manifest,
        &FileMaterializationConfig {
            allow_copy_fallback: force_copy,
            dry_run: opts.is_dry_run(),
            source_roots: source_roots.to_vec(),
            archive_packs: pkg.packs.clone(),
            skip_destination_check: false,
            write_mode: InstallPayloadWriteMode::Direct,
        },
        Some(task_pool_runner),
        ensure_session.sender(),
    )
    .await?;
    ensure_session.finish();
    ensure_progress.finish();

    ui::print_info(format!(
        "Ensured files: reused={} downloaded={}",
        ensured.reused_files, ensured.downloaded_files
    ));
    if !ensured.issues.is_empty() {
        anyhow::bail!(
            "Update file ensure work finished with {} issue(s)",
            ensured.issues.len()
        );
    }

    Ok(())
}
