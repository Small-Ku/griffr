use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::Path;

use crate::error::{Error, Result};
use crate::patch_apply::{
    write_asset_storage_layout, AssetStorageLayout, PatchPlan, PATCH_DEFERRED_DIR,
};
use crate::task_pool::verify::file_md5;
use crate::{griffr_patch_path, DELETE_FILES_MANIFEST_NAME, PATCH_MANIFEST_NAME, PATCH_STAGE_DIR};

use super::super::super::extract::{
    collect_staged_files, commit_file_jobs, move_path_replace_cross_volume, CommitFileJob,
};

pub(super) fn remove_path_if_exists(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            std::fs::remove_dir_all(path).map_err(|source| Error::IoAt {
                action: "remove file or directory",
                path: path.to_path_buf(),
                source,
            })
        }
        Ok(_) => std::fs::remove_file(path).map_err(|source| Error::IoAt {
            action: "remove file or directory",
            path: path.to_path_buf(),
            source,
        }),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::IoAt {
            action: "query file metadata/stat for",
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub(super) fn move_file_cross_volume(source: &Path, target: &Path) -> Result<()> {
    move_path_replace_cross_volume(source, target)
}

pub(super) fn move_directory_contents(source: &Path, target: &Path) -> Result<()> {
    if !source.exists() {
        std::fs::create_dir_all(target).map_err(|source_error| Error::IoAt {
            action: "create directory",
            path: target.to_path_buf(),
            source: source_error,
        })?;
        return Ok(());
    }
    std::fs::create_dir_all(target).map_err(|source_error| Error::IoAt {
        action: "create directory",
        path: target.to_path_buf(),
        source: source_error,
    })?;
    for entry in std::fs::read_dir(source).map_err(|source_error| Error::IoAt {
        action: "read directory",
        path: source.to_path_buf(),
        source: source_error,
    })? {
        let entry = entry.map_err(|source_error| Error::IoAt {
            action: "read directory",
            path: source.to_path_buf(),
            source: source_error,
        })?;
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());
        let file_type = entry.file_type().map_err(|source_error| Error::IoAt {
            action: "query file metadata/stat for",
            path: source_path.clone(),
            source: source_error,
        })?;
        if file_type.is_dir() {
            move_directory_contents(&source_path, &target_path)?;
            let _ = std::fs::remove_dir(&source_path);
        } else {
            if target_path.exists() {
                let source_metadata =
                    std::fs::metadata(&source_path).map_err(|source_error| Error::IoAt {
                        action: "query file metadata/stat for",
                        path: source_path.clone(),
                        source: source_error,
                    })?;
                let target_metadata =
                    std::fs::metadata(&target_path).map_err(|source_error| Error::IoAt {
                        action: "query file metadata/stat for",
                        path: target_path.clone(),
                        source: source_error,
                    })?;
                if !target_metadata.is_file()
                    || source_metadata.len() != target_metadata.len()
                    || file_md5(&source_path)? != file_md5(&target_path)?
                {
                    return Err(Error::Message {
                        context: "VFS error: ",
                        detail: format!(
                            "External asset relocation conflict at {}",
                            target_path.display()
                        ),
                    });
                }
                std::fs::remove_file(&source_path).map_err(|source_error| Error::IoAt {
                    action: "remove file or directory",
                    path: source_path.clone(),
                    source: source_error,
                })?;
                continue;
            }
            move_file_cross_volume(&source_path, &target_path)?;
        }
    }
    Ok(())
}

pub(super) fn create_directory_link(link: &Path, target: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link).map_err(|source| Error::Message { context: "", detail: format!(
            "Failed to create external asset directory link {} -> {}: {}. Enable Windows Developer Mode or run with permission to create symbolic links",
            link.display(),
            target.display(),
            source
        ) })
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).map_err(|source| Error::Message {
            context: "",
            detail: format!(
                "Failed to create external asset directory link {} -> {}: {}",
                link.display(),
                target.display(),
                source
            ),
        })
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (link, target);
        Err(Error::Message {
            context: "",
            detail: "External asset roots are unsupported on this platform".to_string(),
        })
    }
}

pub(super) fn prepare_external_asset_root(plan: &PatchPlan) -> Result<()> {
    let logical = plan.install_root.join(&plan.vfs_base_path);
    if logical == plan.vfs_destination {
        return Ok(());
    }
    if let Ok(existing_target) = std::fs::read_link(&logical) {
        let resolved_target = if existing_target.is_absolute() {
            existing_target.clone()
        } else {
            logical
                .parent()
                .unwrap_or(Path::new("."))
                .join(&existing_target)
        };
        if resolved_target == plan.vfs_destination {
            std::fs::create_dir_all(&plan.vfs_destination).map_err(|source| Error::IoAt {
                action: "create directory",
                path: plan.vfs_destination.clone(),
                source,
            })?;
            let layout = AssetStorageLayout::new_owned(
                &plan.install_root,
                plan.vfs_base_path.clone(),
                plan.vfs_destination.clone(),
            )?;
            return write_asset_storage_layout(&plan.install_root, &layout);
        }
        return Err(Error::Message {
            context: "VFS error: ",
            detail: format!(
                "VFS path {} already links to {}, not requested external root {}",
                logical.display(),
                existing_target.display(),
                plan.vfs_destination.display()
            ),
        });
    }
    if let Some(parent) = logical.parent() {
        std::fs::create_dir_all(parent).map_err(|source| Error::IoAt {
            action: "create directory",
            path: parent.to_path_buf(),
            source,
        })?;
    }
    move_directory_contents(&logical, &plan.vfs_destination)?;
    if logical.exists() {
        std::fs::remove_dir_all(&logical).map_err(|source| Error::IoAt {
            action: "remove file or directory",
            path: logical.clone(),
            source,
        })?;
    }
    create_directory_link(&logical, &plan.vfs_destination)?;
    let layout = AssetStorageLayout::new_owned(
        &plan.install_root,
        plan.vfs_base_path.clone(),
        plan.vfs_destination.clone(),
    )?;
    write_asset_storage_layout(&plan.install_root, &layout)
}

pub(super) fn is_patch_control_path(relative: &Path) -> bool {
    relative == Path::new(PATCH_MANIFEST_NAME)
        || relative == Path::new(DELETE_FILES_MANIFEST_NAME)
        || relative.starts_with(PATCH_STAGE_DIR)
}

pub(super) fn commit_top_level_files(
    plan: &PatchPlan,
    callback: Option<&mut dyn FnMut(&Path, usize, usize)>,
) -> Result<()> {
    if plan.is_extracted_manifest()
        || !plan.stage_root.try_exists().map_err(|source| Error::IoAt {
            action: "query file metadata/stat for",
            path: plan.stage_root.clone(),
            source,
        })?
    {
        return Ok(());
    }
    let files = collect_staged_files(&plan.stage_root)?;
    let deferred = plan.deferred_paths.iter().cloned().collect::<BTreeSet<_>>();
    let commit_files = files
        .into_iter()
        .filter_map(|source| {
            let relative = source.strip_prefix(&plan.stage_root).ok()?.to_path_buf();
            (!is_patch_control_path(&relative)).then_some((source, relative))
        })
        .collect::<Vec<_>>();
    let jobs: Vec<CommitFileJob> = commit_files
        .into_iter()
        .map(|(source, relative)| {
            let destination = if deferred.contains(&relative) {
                griffr_patch_path(&plan.install_root)
                    .join(PATCH_DEFERRED_DIR)
                    .join(&relative)
            } else {
                plan.install_root.join(&relative)
            };
            CommitFileJob {
                source,
                destination,
                logical_path: relative,
            }
        })
        .collect();
    commit_file_jobs(&jobs, callback)
}
