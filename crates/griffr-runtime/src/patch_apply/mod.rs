mod build_plan;
pub(crate) use build_plan::plan_extracted_patch;
mod dependency;
#[cfg(feature = "hdiff-patch")]
pub(crate) mod hdiff_sf20;
mod metadata;
mod plan;
mod plan_file;
mod recovery;
mod space;
mod space_use;
mod storage;

pub(crate) use dependency::{entry_dependency_indices, entry_wave_indices};

pub use build_plan::check_patch_archives;
pub(crate) use build_plan::{
    build_patch_plan_with_probe_cache, plan_patch_probes, PatchArtifactProbe, PatchProbePlan,
};
pub use metadata::{
    read_predownload_stage_metadata, write_predownload_stage_metadata, PredownloadStageMetadata,
    StagedArchivePart, PREDOWNLOAD_STAGE_METADATA_NAME,
};
pub use plan::{
    PatchApplyOptions, PatchCheckReport, PatchPlan, PlannedPatchEntry, PlannedPatchSource,
};
pub(crate) use plan_file::{read_patch_plan, write_patch_plan};
pub use recovery::{discard_incomplete_patch_apply, get_patch_recovery_state, PatchRecoveryState};
pub use space::available_space;
pub(crate) use storage::write_asset_storage_layout;
pub use storage::{read_asset_storage_layout, AssetStorageLayout};

/// Check the same wire contract at archive staging and recovery.
pub(crate) fn validate_hdiff_input(
    path: &std::path::Path,
    old_size: u64,
    new_size: u64,
) -> crate::error::Result<()> {
    #[cfg(feature = "hdiff-patch")]
    let result = hdiff_sf20::validate_input(path, old_size, new_size);
    #[cfg(not(feature = "hdiff-patch"))]
    let result = {
        let _ = (old_size, new_size);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "HDiff patch feature is disabled",
        ))
    };
    result.map_err(|source| crate::error::Error::IoAt {
        action: "validate HDiff input",
        path: path.to_path_buf(),
        source,
    })
}

pub const PATCH_DEFERRED_DIR: &str = "deferred";
pub const PATCH_PLAN_NAME: &str = "plan.json";
pub const ASSET_STORAGE_METADATA_NAME: &str = ".griffr-storage.json";
pub const ASSET_STORAGE_OWNER_NAME: &str = ".griffr-owner.json";
