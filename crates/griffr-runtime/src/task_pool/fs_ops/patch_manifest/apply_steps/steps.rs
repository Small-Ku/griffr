use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::patch_apply::{PatchPlan, PlannedPatchEntry, PlannedPatchSource, PATCH_DEFERRED_DIR};
use crate::task_pool::verify::VerifiedArtifactCache;
use crate::{griffr_patch_path, ArtifactExpectation, ArtifactProof, ArtifactSource};

use super::super::super::artifact::verify_artifact;
#[cfg(feature = "hdiff-patch")]
use super::super::apply::stage_hdiff_output;
use super::super::apply::{commit_hdiff_patch_output, commit_local_patch_output};
use super::filesystem::remove_path_if_exists;

#[derive(Debug)]
pub(crate) enum PatchEntryPreparation {
    Complete(ArtifactProof),
    #[cfg(feature = "hdiff-patch")]
    Hdiff(crate::task_pool::types::PreparedHdiffPatchOutput),
}

fn entry_logical_path(plan: &PatchPlan, entry: &PlannedPatchEntry) -> String {
    plan.vfs_base_path
        .join(&entry.name)
        .to_string_lossy()
        .replace('\\', "/")
}

pub(super) fn prepare_planned_entry(
    plan: &PatchPlan,
    entry: &PlannedPatchEntry,
    verification_cache: &VerifiedArtifactCache,
    direct_write_root: Option<&Path>,
) -> Result<PatchEntryPreparation> {
    let logical_path = entry_logical_path(plan, entry);
    let expectation = ArtifactExpectation::new(
        &logical_path,
        &entry.expected_md5,
        Some(entry.expected_size),
    );
    if verification_cache
        .build_issue(
            &entry.destination,
            &entry.name,
            &entry.expected_md5,
            Some(entry.expected_size),
        )
        .is_none()
    {
        return verify_artifact(&entry.destination, &expectation, ArtifactSource::Existing)
            .map(PatchEntryPreparation::Complete);
    }
    match &entry.source {
        PlannedPatchSource::AlreadyPresent => Err(Error::Message {
            context: "VFS error: ",
            detail: format!(
                "Patch output {} no longer matches its finished state",
                entry.destination.display()
            ),
        }),
        PlannedPatchSource::Local { payload } => {
            let source = plan.stage_root.join(payload);
            if !source.is_file() {
                return Err(Error::Message {
                    context: "VFS error: ",
                    detail: format!(
                        "Missing local patch payload {} for {}",
                        source.display(),
                        entry.name
                    ),
                });
            }
            commit_local_patch_output(
                &source,
                &entry.destination,
                &expectation,
                crate::task_pool::fs_ops::path_safety::patch_direct_destination(
                    plan,
                    entry,
                    direct_write_root,
                ),
            )
            .map(PatchEntryPreparation::Complete)
        }
        PlannedPatchSource::Hdiff {
            base,
            payload,
            base_md5,
            base_size,
        } => {
            let base_logical = relative_install_path(plan, base)
                .unwrap_or_else(|| base.to_path_buf())
                .to_string_lossy()
                .replace('\\', "/");
            if let Some(issue) =
                verification_cache.build_issue(base, &base_logical, base_md5, Some(*base_size))
            {
                return Err(Error::Message {
                    context: "VFS error: ",
                    detail: format!(
                        "Patch base {} failed verification before applying {}: {:?}",
                        base.display(),
                        entry.name,
                        issue.kind
                    ),
                });
            }
            let payload_path = plan.stage_root.join(payload);
            if !payload_path.is_file() {
                return Err(Error::Message {
                    context: "VFS error: ",
                    detail: format!(
                        "Missing HDiff payload {} for {}",
                        payload_path.display(),
                        entry.name
                    ),
                });
            }
            #[cfg(not(feature = "hdiff-patch"))]
            return Err(Error::Message {
                context: "Patch support unavailable: ",
                detail: "griffr-runtime was built without the hdiff-patch feature".to_string(),
            });
            #[cfg(feature = "hdiff-patch")]
            {
                // The DAG already orders all other consumers before a writer.
                // Never destroy this entry's own base: it must survive a failed
                // decode. An explicit external work directory also remains
                // authoritative for the output allocation.
                let direct = crate::task_pool::fs_ops::path_safety::patch_direct_destination(
                    plan,
                    entry,
                    direct_write_root,
                );
                if let Some(root) = direct {
                    crate::task_pool::fs_ops::path_safety::check_direct_path(
                        root,
                        &entry.destination,
                    )?;
                    if let Some(parent) = entry.destination.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    match std::fs::remove_file(&entry.destination) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                    return Ok(PatchEntryPreparation::Hdiff(
                        crate::task_pool::types::PreparedHdiffPatchOutput::direct(
                            entry.destination.clone(),
                        ),
                    ));
                }
                stage_hdiff_output(
                    &plan.install_root,
                    &entry.destination,
                    plan.work_dir.as_deref(),
                )
                .map(PatchEntryPreparation::Hdiff)
            }
        }
    }
}

pub(super) fn commit_prepared_hdiff_entry(
    plan: &PatchPlan,
    entry: &PlannedPatchEntry,
    temp_path: &Path,
    copy_to_destination_temp: bool,
) -> Result<ArtifactProof> {
    let PlannedPatchSource::Hdiff { .. } = &entry.source else {
        return Err(Error::Message {
            context: "Task pool error: ",
            detail: format!("patch entry {} is not an HDiff continuation", entry.name),
        });
    };
    let logical_path = entry_logical_path(plan, entry);
    commit_hdiff_patch_output(
        &plan.install_root,
        temp_path,
        &entry.destination,
        &logical_path,
        &entry.expected_md5,
        entry.expected_size,
        copy_to_destination_temp,
    )
}

pub(super) fn logical_vfs_root(plan: &PatchPlan) -> PathBuf {
    plan.install_root.join(&plan.vfs_base_path)
}

pub(super) fn physical_delete_path(plan: &PatchPlan, relative: &Path) -> PathBuf {
    if plan.vfs_destination != logical_vfs_root(plan) {
        if let Ok(vfs_relative) = relative.strip_prefix(&plan.vfs_base_path) {
            return plan.vfs_destination.join(vfs_relative);
        }
    }
    plan.install_root.join(relative)
}

pub(super) fn relative_install_path(plan: &PatchPlan, path: &Path) -> Option<PathBuf> {
    if let Ok(vfs_relative) = path.strip_prefix(&plan.vfs_destination) {
        return Some(plan.vfs_base_path.join(vfs_relative));
    }
    path.strip_prefix(&plan.install_root)
        .ok()
        .map(Path::to_path_buf)
}

pub(super) fn final_output_paths(plan: &PatchPlan) -> BTreeSet<PathBuf> {
    plan.entries
        .iter()
        .map(|entry| plan.vfs_base_path.join(&entry.name))
        .collect()
}

#[cfg(test)]
fn entry_waves(plan: &PatchPlan) -> Result<Vec<Vec<&PlannedPatchEntry>>> {
    crate::patch_apply::entry_wave_indices(plan).map(|waves| {
        waves
            .into_iter()
            .map(|wave| wave.into_iter().map(|index| &plan.entries[index]).collect())
            .collect()
    })
}

#[cfg(test)]
pub(super) fn ordered_entries(plan: &PatchPlan) -> Result<Vec<&PlannedPatchEntry>> {
    Ok(entry_waves(plan)?.into_iter().flatten().collect())
}

pub(super) fn delete_unreferenced_paths_before_patch(plan: &PatchPlan) -> Result<()> {
    if plan.delete_paths.is_empty() {
        return Ok(());
    }
    let bases = plan
        .entries
        .iter()
        .filter_map(|entry| match &entry.source {
            PlannedPatchSource::Hdiff { base, .. } => {
                Some(PathBuf::from(crate::artifact::physical_path_key(base)))
            }
            PlannedPatchSource::AlreadyPresent | PlannedPatchSource::Local { .. } => None,
        })
        .collect::<BTreeSet<_>>();
    let outputs = plan
        .entries
        .iter()
        .map(|entry| PathBuf::from(crate::artifact::physical_path_key(&entry.destination)))
        .collect::<BTreeSet<_>>();
    for relative in &plan.delete_paths {
        let path = physical_delete_path(plan, relative);
        let key = PathBuf::from(crate::artifact::physical_path_key(&path));
        if !bases
            .range(key.clone()..)
            .next()
            .is_some_and(|base| base.starts_with(&key))
            && !outputs
                .range(key.clone()..)
                .next()
                .is_some_and(|output| output.starts_with(&key))
        {
            remove_path_if_exists(&path)?;
        }
    }
    Ok(())
}

pub(super) fn apply_remaining_deletes(
    plan: &PatchPlan,
    mut callback: Option<&mut dyn FnMut(&Path, usize, usize)>,
) -> Result<()> {
    let total = plan.delete_paths.len();
    if total > 0 {
        if let Some(callback) = callback.as_deref_mut() {
            callback(Path::new("."), 0, total);
        }
    }
    let outputs = final_output_paths(plan);
    for (index, relative) in plan.delete_paths.iter().enumerate() {
        if !outputs.contains(relative) {
            remove_path_if_exists(&physical_delete_path(plan, relative))?;
        }
        if let Some(callback) = callback.as_deref_mut() {
            callback(relative, index + 1, total);
        }
    }
    Ok(())
}

pub(super) fn commit_deferred_files(plan: &PatchPlan) -> Result<()> {
    let deferred_root = griffr_patch_path(&plan.install_root).join(PATCH_DEFERRED_DIR);
    for relative in &plan.deferred_paths {
        let source = deferred_root.join(relative);
        if !source.is_file() {
            return Err(Error::Message {
                context: "VFS error: ",
                detail: format!(
                    "Missing deferred patch file {} before final commit",
                    source.display()
                ),
            });
        }
        let target = plan.install_root.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|source_error| Error::IoAt {
                action: "create directory",
                path: parent.to_path_buf(),
                source: source_error,
            })?;
        }
        // Preserve the private marker until final state cleanup. A crash after
        // the atomic replace can resume with the same persisted plan.
        let bytes = std::fs::read(&source).map_err(|error| Error::IoAt {
            action: "open file",
            path: source,
            source: error,
        })?;
        super::super::super::artifact::write_atomic_bytes(&target, &bytes)?;
    }
    Ok(())
}

pub(super) fn cleanup_staging(plan: &PatchPlan) -> Result<()> {
    if plan.stage_root.exists() {
        std::fs::remove_dir_all(&plan.stage_root).map_err(|source| Error::IoAt {
            action: "remove file or directory",
            path: plan.stage_root.clone(),
            source,
        })?;
    }
    Ok(())
}

pub(super) fn remove_patch_state_dir(plan: &PatchPlan) -> Result<()> {
    let patch_root = griffr_patch_path(&plan.install_root);
    if patch_root.exists() {
        std::fs::remove_dir_all(&patch_root).map_err(|source| Error::IoAt {
            action: "remove file or directory",
            path: patch_root,
            source,
        })?;
    }
    Ok(())
}
