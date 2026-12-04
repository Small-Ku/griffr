use std::collections::BTreeSet;
use std::path::Path;

use crate::error::{Error, Result};
use crate::patch_apply::{write_patch_plan, PatchPlan};
use crate::task_pool::verify::VerifiedArtifactCache;
use crate::ArtifactProof;
pub(crate) use steps::PatchEntryPreparation;

mod filesystem;
mod steps;

use filesystem::{commit_top_level_files, prepare_external_asset_root};
#[cfg(test)]
use steps::ordered_entries;
use steps::{
    apply_remaining_deletes, cleanup_staging, commit_deferred_files, commit_prepared_hdiff_entry,
    delete_unreferenced_paths_before_patch, final_output_paths, prepare_planned_entry,
    remove_patch_state_dir,
};

pub(crate) fn prepare_patch_apply(
    plan: &PatchPlan,
    commit_callback: Option<&mut dyn FnMut(&Path, usize, usize)>,
) -> Result<()> {
    plan.validate()?;
    for entry in &plan.entries {
        if let crate::PlannedPatchSource::Hdiff {
            payload, base_size, ..
        } = &entry.source
        {
            let result = crate::patch_apply::validate_hdiff_input(
                &plan.stage_root.join(payload),
                *base_size,
                entry.expected_size,
            );
            if let Err(error) = result {
                // Already committed entries no longer require a base or payload.
                if crate::task_pool::verify::build_issue(
                    &entry.destination,
                    &entry.name,
                    &entry.expected_md5,
                    Some(entry.expected_size),
                )
                .is_some()
                {
                    return Err(error);
                }
            }
        }
    }
    #[cfg(feature = "hdiff-patch")]
    super::apply::reclaim_hdiff_outputs(plan)?;
    write_patch_plan(plan)?;
    prepare_external_asset_root(plan)?;
    commit_top_level_files(plan, commit_callback)?;
    delete_unreferenced_paths_before_patch(plan)
}

pub(crate) fn prepare_patch_entry(
    plan: &PatchPlan,
    entry_index: usize,
    verification_cache: &VerifiedArtifactCache,
    direct_write_root: Option<&Path>,
) -> Result<PatchEntryPreparation> {
    let entry = plan
        .entries
        .get(entry_index)
        .ok_or_else(|| Error::Message {
            context: "Task pool error: ",
            detail: format!("patch entry index {entry_index} is out of range"),
        })?;
    prepare_planned_entry(plan, entry, verification_cache, direct_write_root).map_err(|error| {
        Error::Message {
            context: "",
            detail: format!("Failed to apply patch entry {}: {}", entry.name, error),
        }
    })
}

pub(crate) fn commit_hdiff_patch_entry(
    plan: &PatchPlan,
    entry_index: usize,
    temp_path: &Path,
    copy_to_destination_temp: bool,
) -> Result<ArtifactProof> {
    let entry = plan
        .entries
        .get(entry_index)
        .ok_or_else(|| Error::Message {
            context: "Task pool error: ",
            detail: format!("patch entry index {entry_index} is out of range"),
        })?;
    commit_prepared_hdiff_entry(plan, entry, temp_path, copy_to_destination_temp).map_err(|error| {
        Error::Message {
            context: "",
            detail: format!("Failed to apply patch entry {}: {}", entry.name, error),
        }
    })
}

pub(crate) fn release_patch_base(plan: &PatchPlan, base: &Path) -> Result<()> {
    let delete_set = plan.delete_paths.iter().cloned().collect::<BTreeSet<_>>();
    let outputs = final_output_paths(plan);
    let Some(relative) = steps::relative_install_path(plan, base) else {
        return Ok(());
    };
    if delete_set.contains(&relative) && !outputs.contains(&relative) {
        filesystem::remove_path_if_exists(base)?;
    }
    Ok(())
}

pub(crate) fn apply_patch_deletes(
    plan: &PatchPlan,
    callback: Option<&mut dyn FnMut(&Path, usize, usize)>,
) -> Result<()> {
    apply_remaining_deletes(plan, callback)
}

pub(crate) fn commit_deferred_patch_files(plan: &PatchPlan) -> Result<()> {
    cleanup_staging(plan)?;
    commit_deferred_files(plan)
}

pub(crate) fn clean_patch_apply(plan: &PatchPlan) -> Result<()> {
    if plan.is_extracted_manifest() {
        for name in [
            crate::PATCH_MANIFEST_NAME,
            crate::DELETE_FILES_MANIFEST_NAME,
        ] {
            let path = plan.install_root.join(name);
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(Error::IoAt {
                        action: "remove file",
                        path,
                        source,
                    })
                }
            }
        }
    }
    remove_patch_state_dir(plan)
}

#[cfg(test)]
mod tests;
