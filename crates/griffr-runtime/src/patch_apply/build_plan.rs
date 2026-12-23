use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::download::extractor::ArchiveIndex;
use crate::error::{Error, Result};
use crate::task_pool::fs_ops::{
    parse_delete_files_manifest, path_safety::parse_safe_relative_path, storage_volume_group_key,
};
use crate::task_pool::verify::VerifiedArtifactCache;
use crate::{
    dir_size_sync, DELETE_FILES_MANIFEST_NAME, PATCH_DIFF_STAGE_DIR, PATCH_FILES_STAGE_DIR,
    PATCH_MANIFEST_NAME, PATCH_STAGE_DIR,
};

use super::plan::{parse_patch_entry_path, resolve_patch_base_path};
use super::{
    available_space, read_asset_storage_layout, space_use::simulate_space_peaks, PatchApplyOptions,
    PatchCheckReport, PatchPlan, PlannedPatchEntry, PlannedPatchSource,
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PatchArtifactProbe {
    pub(crate) path: PathBuf,
    pub(crate) logical_path: String,
    pub(crate) expected_md5: String,
    pub(crate) expected_size: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct PatchProbePlan {
    pub(crate) artifacts: Vec<PatchArtifactProbe>,
    pub(crate) relocation_root: Option<PathBuf>,
}

fn normalized_archive_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn archive_payload_path(stage_subdir: &str, raw: &str) -> Result<PathBuf> {
    let relative = parse_safe_relative_path("patch archive payload", raw)?;
    let stage_subdir_path = Path::new(stage_subdir);
    if relative.starts_with(PATCH_STAGE_DIR) {
        return Ok(relative);
    }
    if relative.starts_with(stage_subdir_path) {
        return Ok(Path::new(PATCH_STAGE_DIR).join(relative));
    }
    Ok(Path::new(PATCH_STAGE_DIR)
        .join(stage_subdir_path)
        .join(relative))
}

fn is_patch_archive_control_path(path: &Path) -> bool {
    path == Path::new(PATCH_MANIFEST_NAME)
        || path == Path::new(DELETE_FILES_MANIFEST_NAME)
        || path.starts_with(PATCH_STAGE_DIR)
}

fn planned_patch_extract_bytes(
    plan: &PatchPlan,
    archive_entries: &std::collections::BTreeMap<String, u64>,
) -> u64 {
    let selected_payloads = plan
        .entries
        .iter()
        .filter_map(|entry| match &entry.source {
            PlannedPatchSource::Local { payload } | PlannedPatchSource::Hdiff { payload, .. } => {
                Some(normalized_archive_path(payload).to_ascii_lowercase())
            }
            PlannedPatchSource::AlreadyPresent => None,
        })
        .collect::<BTreeSet<_>>();

    archive_entries
        .iter()
        .filter_map(|(name, size)| {
            let relative = Path::new(name);
            if relative == Path::new(PATCH_MANIFEST_NAME)
                || relative == Path::new(DELETE_FILES_MANIFEST_NAME)
            {
                return None;
            }
            if relative.starts_with(PATCH_STAGE_DIR)
                && !selected_payloads.contains(&name.to_ascii_lowercase())
            {
                return None;
            }
            Some(*size)
        })
        .sum()
}

fn metadata_len(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn directory_is_empty(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(true);
    }
    let mut entries = std::fs::read_dir(path).map_err(|source| Error::IoAt {
        action: "read directory",
        path: path.to_path_buf(),
        source,
    })?;
    Ok(entries.next().is_none())
}

fn same_link_target(link: &Path, target: &Path) -> bool {
    std::fs::read_link(link)
        .ok()
        .map(|existing| {
            let resolved = if existing.is_absolute() {
                existing
            } else {
                link.parent().unwrap_or(Path::new(".")).join(existing)
            };
            resolved == target
        })
        .unwrap_or(false)
}

fn verify_space_requirements(
    install_root: &Path,
    install_bytes: u64,
    install_available: Option<u64>,
    external: Option<(&Path, u64, Option<u64>)>,
    work: Option<(&Path, u64, Option<u64>)>,
) -> Result<()> {
    let mut groups = vec![(
        install_root.to_path_buf(),
        install_bytes,
        install_available,
        vec!["install"],
    )];
    for (path, required, available, label) in external
        .map(|(path, required, available)| (path, required, available, "VFS"))
        .into_iter()
        .chain(work.map(|(path, required, available)| (path, required, available, "work")))
    {
        if required == 0 {
            continue;
        }
        let volume_key = storage_volume_group_key(path);
        if let Some(group) = groups
            .iter_mut()
            .find(|(group_path, ..)| storage_volume_group_key(group_path) == volume_key)
        {
            // Each role already reports the simulated peak for this physical
            // volume, so aliases use max rather than double-counting it.
            group.1 = group.1.max(required);
            group.3.push(label);
        } else {
            groups.push((path.to_path_buf(), required, available, vec![label]));
        }
    }

    for (path, required, available, labels) in groups {
        if available.is_some_and(|available| available < required) {
            return Err(Error::Message { context: "VFS error: ", detail: format!(
                "The patch check needs about {} bytes of peak free space for {} data on the volume that contains {}, but only {} bytes are free",
                required,
                labels.join(" + "),
                path.display(),
                available.unwrap_or_default()
            ) });
        }
    }
    Ok(())
}

pub fn check_patch_archives(
    volumes: Vec<PathBuf>,
    install_root: &Path,
    password: Option<&str>,
    options: &PatchApplyOptions,
) -> Result<PatchCheckReport> {
    let options = options.resolved_for_install(install_root)?;
    let extractor = crate::download::extractor::MultiVolumeExtractor::new(volumes)?;
    let archive_index = extractor.read_patch_payload(password)?;
    let stage_root = options
        .work_dir
        .as_deref()
        .unwrap_or_else(|| install_root.parent().unwrap_or(install_root))
        .join(".griffr-check");
    let (_, report) = build_patch_plan(install_root, &stage_root, &archive_index, &options)?;
    Ok(report)
}

fn build_patch_plan(
    install_root: &Path,
    stage_root: &Path,
    archive_index: &ArchiveIndex,
    options: &PatchApplyOptions,
) -> Result<(PatchPlan, PatchCheckReport)> {
    let mut strict_options = options.clone();
    strict_options.closure_paths.clear();
    build_patch_plan_with_probe_cache(
        install_root,
        stage_root,
        archive_index,
        &strict_options,
        &VerifiedArtifactCache::default(),
        None,
        &BTreeSet::new(),
        None,
    )
}

pub(crate) fn plan_patch_probes(
    install_root: &Path,
    archive_index: &ArchiveIndex,
    options: &PatchApplyOptions,
) -> Result<PatchProbePlan> {
    let mut options = options.resolved_for_install(install_root)?;
    if let Some(storage_layout) = read_asset_storage_layout(install_root)? {
        match options.external_asset_root.as_ref() {
            Some(requested) if requested != &storage_layout.external_asset_root => {
                return Err(Error::Message { context: "Configuration error: ", detail: format!(
                    "Install already manages patch asset storage at {}; requested external root {} does not match",
                    storage_layout.external_asset_root.display(),
                    requested.display()
                ) });
            }
            Some(_) => {}
            None => options.external_asset_root = Some(storage_layout.external_asset_root),
        }
    }
    let manifest = archive_index
        .patch_manifest
        .as_ref()
        .ok_or_else(|| Error::Message {
            context: "VFS error: ",
            detail: format!("Patch archive is missing {PATCH_MANIFEST_NAME}"),
        })?;
    let vfs_base_path = resolve_patch_base_path(
        &manifest.vfs_base_path,
        options.external_asset_root.as_deref(),
    )?;
    let logical_vfs_destination = install_root.join(&vfs_base_path);
    let vfs_destination = options
        .external_asset_root
        .clone()
        .unwrap_or_else(|| logical_vfs_destination.clone());

    let mut artifacts = BTreeSet::new();
    for entry in &manifest.files {
        let relative = parse_patch_entry_path(
            "patch.json file name",
            &entry.name,
            manifest.vfs_base_path.is_empty(),
        )?;
        let existing_path = if options.external_asset_root.is_some() {
            logical_vfs_destination.join(&relative)
        } else {
            vfs_destination.join(&relative)
        };
        artifacts.insert(PatchArtifactProbe {
            path: existing_path,
            logical_path: relative.to_string_lossy().replace('\\', "/"),
            expected_md5: entry.md5.clone(),
            expected_size: entry.size,
        });
        if entry.effective_local_path().is_none() {
            for diff in &entry.patch {
                let base_relative = parse_patch_entry_path(
                    "patch.json base_file",
                    diff.effective_base_file(),
                    manifest.vfs_base_path.is_empty(),
                )?;
                artifacts.insert(PatchArtifactProbe {
                    path: logical_vfs_destination.join(&base_relative),
                    logical_path: base_relative.to_string_lossy().replace('\\', "/"),
                    expected_md5: diff.base_md5.clone(),
                    expected_size: diff.base_size,
                });
            }
        }
    }

    let relocation_root = (options.external_asset_root.is_some()
        && !same_link_target(&logical_vfs_destination, &vfs_destination))
    .then_some(logical_vfs_destination);
    Ok(PatchProbePlan {
        artifacts: artifacts.into_iter().collect(),
        relocation_root,
    })
}

pub(crate) fn build_patch_plan_with_probe_cache(
    install_root: &Path,
    stage_root: &Path,
    archive_index: &ArchiveIndex,
    options: &PatchApplyOptions,
    verification_cache: &VerifiedArtifactCache,
    measured_relocation_bytes: Option<u64>,
    excluded_commit_paths: &BTreeSet<String>,
    direct_expected_files: Option<&BTreeMap<String, griffr_hypergryph_api::GameFileEntry>>,
) -> Result<(PatchPlan, PatchCheckReport)> {
    let mut options = options.resolved_for_install(install_root)?;
    if let Some(storage_layout) = read_asset_storage_layout(install_root)? {
        match options.external_asset_root.as_ref() {
            Some(requested) if requested != &storage_layout.external_asset_root => {
                return Err(Error::Message { context: "Configuration error: ", detail: format!(
                    "Install already manages patch asset storage at {}; requested external root {} does not match",
                    storage_layout.external_asset_root.display(),
                    requested.display()
                ) });
            }
            Some(_) => {}
            None => options.external_asset_root = Some(storage_layout.external_asset_root),
        }
    }
    let manifest = archive_index
        .patch_manifest
        .as_ref()
        .ok_or_else(|| Error::Message {
            context: "VFS error: ",
            detail: format!("Patch archive is missing {PATCH_MANIFEST_NAME}"),
        })?;
    let vfs_base_path = resolve_patch_base_path(
        &manifest.vfs_base_path,
        options.external_asset_root.as_deref(),
    )?;
    let logical_vfs_destination = install_root.join(&vfs_base_path);
    let vfs_destination = options
        .external_asset_root
        .clone()
        .unwrap_or_else(|| logical_vfs_destination.clone());
    if options.external_asset_root.is_some() {
        if vfs_destination == logical_vfs_destination || vfs_destination.starts_with(install_root) {
            return Err(Error::Message {
                context: "VFS error: ",
                detail: format!(
                    "External asset root {} must be outside the install root and differ from {}",
                    vfs_destination.display(),
                    logical_vfs_destination.display()
                ),
            });
        }
        if !directory_is_empty(&vfs_destination)?
            && !same_link_target(&logical_vfs_destination, &vfs_destination)
        {
            return Err(Error::Message {
                context: "VFS error: ",
                detail: format!(
                    "External asset root {} is not empty and is not the current target of {}",
                    vfs_destination.display(),
                    logical_vfs_destination.display()
                ),
            });
        }
    }
    let delete_paths =
        parse_delete_files_manifest(archive_index.delete_manifest.as_deref().unwrap_or_default())?
            .into_iter()
            .filter(|relative| {
                !excluded_commit_paths
                    .contains(&normalized_archive_path(relative).to_ascii_lowercase())
            })
            .collect::<Vec<_>>();
    let delete_set = delete_paths.iter().cloned().collect::<BTreeSet<_>>();
    // Use the actual extraction set for deferred commits and capacity estimates.
    // Excluded paths belong to the outer transaction, not the patch plan.
    let selected_archive_entries = archive_index
        .entries
        .iter()
        .filter(|(name, _)| !excluded_commit_paths.contains(&name.to_ascii_lowercase()))
        .map(|(name, size)| (name.clone(), *size))
        .collect::<BTreeMap<_, _>>();
    let archive_entries = &selected_archive_entries;
    let top_level_growth = archive_entries
        .iter()
        .filter_map(|(name, size)| {
            let relative = PathBuf::from(name);
            if is_patch_archive_control_path(&relative) {
                return None;
            }
            let existing = metadata_len(&install_root.join(&relative));
            Some(size.saturating_sub(existing))
        })
        .sum::<u64>();
    let (entries, final_delta, delegated_entries) = select_patch_entries(
        manifest,
        &logical_vfs_destination,
        &vfs_destination,
        verification_cache,
        &vfs_base_path,
        &options.closure_paths,
        |path| archive_entries.contains_key(&normalized_archive_path(path)),
        |path| path,
    )?;

    let logical_outputs = entries
        .iter()
        .map(|entry| {
            crate::normalize_logical_path(&normalized_archive_path(
                &vfs_base_path.join(&entry.name),
            ))
        })
        .chain(delegated_entries.iter().cloned())
        .collect::<BTreeSet<_>>();
    let conflicting_deletes = delete_paths
        .iter()
        .filter(|relative| {
            logical_outputs.contains(&crate::normalize_logical_path(&normalized_archive_path(
                relative,
            )))
        })
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>();
    if !conflicting_deletes.is_empty() {
        return Err(Error::Message {
            context: "VFS error: ",
            detail: format!(
                "Delete manifest conflicts with patch outputs: {}",
                conflicting_deletes.join(", ")
            ),
        });
    }

    let vfs_growth = final_delta.max(0) as u64;
    let relocating_vfs_bytes = if options.external_asset_root.is_some()
        && !same_link_target(&logical_vfs_destination, &vfs_destination)
    {
        measured_relocation_bytes
            .map(Ok)
            .unwrap_or_else(|| dir_size_sync(&logical_vfs_destination))?
    } else {
        0
    };
    let delete_bytes = delete_set
        .iter()
        .map(|relative| metadata_len(&install_root.join(relative)))
        .sum::<u64>();
    let final_growth = top_level_growth
        .saturating_add(vfs_growth)
        .saturating_sub(delete_bytes);

    let deferred_paths = [PathBuf::from("config.ini")]
        .into_iter()
        .filter(|path| archive_entries.contains_key(&normalized_archive_path(path)))
        .collect::<Vec<_>>();
    let plan = PatchPlan {
        schema_version: PatchPlan::SCHEMA_VERSION,
        install_root: install_root.to_path_buf(),
        stage_root: stage_root.to_path_buf(),
        vfs_base_path,
        vfs_destination,
        work_dir: options.work_dir.clone(),
        entries,
        delete_paths,
        deferred_paths,
    };
    plan.validate()?;
    let planned_extract_bytes = planned_patch_extract_bytes(&plan, archive_entries);
    let peaks = simulate_space_peaks(
        &plan,
        archive_entries,
        planned_extract_bytes,
        relocating_vfs_bytes,
        direct_expected_files,
    )?;
    let install_peak = peaks.install;
    let vfs_peak = if options.external_asset_root.is_some() {
        peaks.vfs
    } else {
        install_peak
    };
    let work_bytes = if options.work_dir.is_some() {
        peaks.work
    } else {
        0
    };
    let available_install_bytes = available_space(install_root)?;
    let available_vfs_bytes = match options.external_asset_root.as_deref() {
        Some(path) => available_space(path)?,
        None => available_install_bytes,
    };
    let available_work_bytes = match options.work_dir.as_deref() {
        Some(path) => available_space(path)?,
        None => available_install_bytes,
    };
    verify_space_requirements(
        install_root,
        install_peak,
        available_install_bytes,
        options
            .external_asset_root
            .as_deref()
            .map(|path| (path, vfs_peak, available_vfs_bytes)),
        options
            .work_dir
            .as_deref()
            .map(|path| (path, work_bytes, available_work_bytes)),
    )?;

    let report = PatchCheckReport {
        archive_uncompressed_bytes: archive_index.total_uncompressed_bytes,
        planned_extract_bytes,
        estimated_final_growth_bytes: final_growth,
        estimated_install_peak_bytes: install_peak,
        estimated_vfs_peak_bytes: vfs_peak,
        estimated_work_bytes: work_bytes,
        available_install_bytes,
        available_vfs_bytes,
        available_work_bytes,
        patch_entries: plan.entries.len(),
        delegated_entries,
        delete_entries: plan.delete_paths.len(),
    };
    Ok((plan, report))
}

fn select_patch_entries(
    manifest: &griffr_hypergryph_api::ResourcePatch,
    logical_vfs_destination: &Path,
    vfs_destination: &Path,
    verification_cache: &VerifiedArtifactCache,
    vfs_base_path: &Path,
    closure_paths: &BTreeSet<String>,
    payload_exists: impl Fn(&Path) -> bool,
    payload_relative: impl Fn(PathBuf) -> PathBuf,
) -> Result<(Vec<PlannedPatchEntry>, i128, Vec<String>)> {
    let mut entries = Vec::with_capacity(manifest.files.len());
    let mut missing = Vec::new();
    let mut delegated = Vec::new();
    let mut final_delta: i128 = 0;

    for entry in &manifest.files {
        let relative = parse_patch_entry_path(
            "patch.json file name",
            &entry.name,
            manifest.vfs_base_path.is_empty(),
        )?;
        let destination = vfs_destination.join(&relative);
        let logical_destination = logical_vfs_destination.join(&relative);
        let logical = relative.to_string_lossy().replace('\\', "/");
        let existing_path = &logical_destination;
        let existing_size = metadata_len(existing_path);
        let closure_path =
            crate::normalize_logical_path(&normalized_archive_path(&vfs_base_path.join(&relative)));
        // Delegation does not make an archive source valid. It only allows
        // an unavailable source to be omitted when the outer transaction
        // owns a separate, authoritative repair/verification path.
        let can_delegate = closure_paths.contains(&closure_path);
        let source = if verification_cache
            .build_issue(existing_path, &logical, &entry.md5, Some(entry.size))
            .is_none()
        {
            PlannedPatchSource::AlreadyPresent
        } else if let Some(local_path) = entry.effective_local_path() {
            let archive_path = archive_payload_path(PATCH_FILES_STAGE_DIR, local_path)?;
            if !payload_exists(&archive_path) {
                if can_delegate {
                    delegated.push(closure_path.clone());
                    continue;
                }
                missing.push(format!(
                    "{} (missing local payload {})",
                    entry.name,
                    archive_path.display()
                ));
                continue;
            }
            PlannedPatchSource::Local {
                payload: payload_relative(archive_path),
            }
        } else {
            let mut selected = None;
            let mut failures = Vec::new();
            for diff in &entry.patch {
                let base_relative = parse_patch_entry_path(
                    "patch.json base_file",
                    diff.effective_base_file(),
                    manifest.vfs_base_path.is_empty(),
                )?;
                let verified_base = logical_vfs_destination.join(&base_relative);
                let planned_base = vfs_destination.join(&base_relative);
                let base_logical = base_relative.to_string_lossy().replace('\\', "/");
                let payload =
                    archive_payload_path(PATCH_DIFF_STAGE_DIR, diff.effective_patch_path())?;
                if verification_cache
                    .build_issue(
                        &verified_base,
                        &base_logical,
                        &diff.base_md5,
                        Some(diff.base_size),
                    )
                    .is_some()
                {
                    failures.push(format!("{} (base mismatch)", base_relative.display()));
                    continue;
                }
                if !payload_exists(&payload) {
                    failures.push(format!("{} (payload missing)", payload.display()));
                    continue;
                }
                selected = Some(PlannedPatchSource::Hdiff {
                    base: planned_base,
                    payload: payload_relative(payload),
                    base_md5: diff.base_md5.clone(),
                    base_size: diff.base_size,
                });
                break;
            }
            match selected {
                Some(source) => source,
                None => {
                    if can_delegate {
                        delegated.push(closure_path.clone());
                        continue;
                    }
                    missing.push(format!(
                        "{} ({})",
                        entry.name,
                        if failures.is_empty() {
                            "no patch candidates".to_string()
                        } else {
                            failures.join("; ")
                        }
                    ));
                    continue;
                }
            }
        };
        final_delta += i128::from(entry.size) - i128::from(existing_size);
        entries.push(PlannedPatchEntry {
            name: logical,
            destination,
            expected_md5: entry.md5.clone(),
            expected_size: entry.size,
            source,
        });
    }

    if !missing.is_empty() {
        return Err(Error::Message {
            context: "VFS error: ",
            detail: format!(
                "The patch check found entries that cannot be repaired: {}",
                missing.join(", ")
            ),
        });
    }

    Ok((entries, final_delta, delegated))
}

pub(crate) fn plan_extracted_patch(install_root: &Path) -> Result<Option<PatchPlan>> {
    let manifest_path = install_root.join(PATCH_MANIFEST_NAME);
    let stage_root = install_root.join(PATCH_STAGE_DIR);
    let manifest: griffr_hypergryph_api::ResourcePatch = match std::fs::read(&manifest_path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !stage_root.exists() => {
            return Ok(None);
        }
        Err(source) => {
            return Err(Error::IoAt {
                action: "open file",
                path: manifest_path,
                source,
            })
        }
    };
    let vfs_base_path = resolve_patch_base_path(&manifest.vfs_base_path, None)?;
    let vfs_destination = install_root.join(&vfs_base_path);
    let (entries, _, _) = select_patch_entries(
        &manifest,
        &vfs_destination,
        &vfs_destination,
        &VerifiedArtifactCache::default(),
        &vfs_base_path,
        &BTreeSet::new(),
        |path| install_root.join(path).is_file(),
        |path| {
            path.strip_prefix(PATCH_STAGE_DIR)
                .expect("patch payload prefix")
                .to_path_buf()
        },
    )?;
    let delete_manifest = install_root.join(DELETE_FILES_MANIFEST_NAME);
    let delete_paths = match std::fs::read_to_string(&delete_manifest) {
        Ok(contents) => parse_delete_files_manifest(&contents)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(source) => {
            return Err(Error::IoAt {
                action: "open file",
                path: delete_manifest,
                source,
            })
        }
    };
    let plan = PatchPlan {
        schema_version: PatchPlan::SCHEMA_VERSION,
        install_root: install_root.to_path_buf(),
        stage_root,
        vfs_base_path,
        vfs_destination,
        work_dir: None,
        entries,
        delete_paths,
        deferred_paths: Vec::new(),
    };
    plan.validate()?;
    Ok(Some(plan))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn planned_extract_bytes_excludes_controls_and_unused_patch_payloads() {
        let root = PathBuf::from("/install");
        let plan = PatchPlan {
            schema_version: PatchPlan::SCHEMA_VERSION,
            install_root: root.clone(),
            stage_root: PathBuf::from("/stage"),
            vfs_base_path: PathBuf::from("VFS"),
            vfs_destination: root.join("VFS"),
            work_dir: None,
            entries: vec![
                PlannedPatchEntry {
                    name: "ready.bin".to_string(),
                    destination: root.join("VFS/ready.bin"),
                    expected_md5: "ready".to_string(),
                    expected_size: 1,
                    source: PlannedPatchSource::AlreadyPresent,
                },
                PlannedPatchEntry {
                    name: "local.bin".to_string(),
                    destination: root.join("VFS/local.bin"),
                    expected_md5: "local".to_string(),
                    expected_size: 4,
                    source: PlannedPatchSource::Local {
                        payload: PathBuf::from("vfs_files/files/local.bin"),
                    },
                },
                PlannedPatchEntry {
                    name: "diff.bin".to_string(),
                    destination: root.join("VFS/diff.bin"),
                    expected_md5: "diff".to_string(),
                    expected_size: 5,
                    source: PlannedPatchSource::Hdiff {
                        base: root.join("VFS/base.bin"),
                        payload: PathBuf::from("vfs_files/vfs_patch/diff.patch"),
                        base_md5: "base".to_string(),
                        base_size: 1,
                    },
                },
            ],
            delete_paths: Vec::new(),
            deferred_paths: vec![PathBuf::from("config.ini")],
        };
        let archive = BTreeMap::from([
            ("top-level.bin".to_string(), 10),
            ("config.ini".to_string(), 1),
            (PATCH_MANIFEST_NAME.to_string(), 2),
            (DELETE_FILES_MANIFEST_NAME.to_string(), 3),
            ("vfs_files/files/local.bin".to_string(), 4),
            ("vfs_files/files/unused.bin".to_string(), 100),
            ("vfs_files/vfs_patch/diff.patch".to_string(), 5),
            ("vfs_files/vfs_patch/unused.patch".to_string(), 200),
        ]);

        assert_eq!(planned_patch_extract_bytes(&plan, &archive), 20);
    }
}
