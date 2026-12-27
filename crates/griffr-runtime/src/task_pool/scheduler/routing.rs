use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rapidhash::RapidHashMap as HashMap;

use crate::download::extractor::safe_relative_archive_path;
use crate::task_pool::{ArchiveRangePriority, ArchiveSource, ServiceEstimate, Task, TransferClass};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunClass {
    AsyncIo,
    Cpu,
    Blocking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NetworkClass {
    General,
    Vfs,
    Archive,
    ArchiveBackground,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StorageReservation {
    pub(super) volume: String,
    pub(super) probe_path: PathBuf,
    pub(super) bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResourceRequest {
    pub(super) run: RunClass,
    pub(super) cpu_on_async: bool,
    pub(super) hdiff_decoder_start: bool,
    pub(super) network: Option<NetworkClass>,
    pub(super) read_volumes: Vec<String>,
    pub(super) write_volumes: Vec<String>,
    pub(super) metadata_volumes: Vec<String>,
    pub(super) archive_save_volumes: Vec<String>,
    pub(super) archive_commit_volumes: Vec<(String, bool)>,
    pub(super) extract: bool,
    pub(super) mutation_paths: Vec<String>,
    pub(super) storage_reservations: Vec<StorageReservation>,
    pub(super) service_estimate: ServiceEstimate,
    pub(super) priority_cost: u64,
    pub(super) reuse_probe: bool,
    pub(super) reuse_commit: bool,
}

#[derive(Debug, Default)]
pub(super) struct VolumeKeyCache {
    entries: HashMap<PathBuf, String>,
    hits: usize,
    misses: usize,
}

impl VolumeKeyCache {
    fn resolve(&mut self, path: &Path) -> String {
        if let Some(volume) = self.entries.get(path) {
            self.hits = self.hits.saturating_add(1);
            return volume.clone();
        }
        self.misses = self.misses.saturating_add(1);
        let volume = crate::task_pool::fs_ops::storage_volume_group_key(path);
        self.entries.insert(path.to_path_buf(), volume.clone());
        volume
    }

    /// Verify tasks are regular manifest files in the common case. Routing by
    /// their parent directory preserves mount-point boundaries while collapsing
    /// thousands of sibling files into one physical-volume lookup. A file-level
    /// symlink may still resolve elsewhere, but this identity is only an I/O
    /// admission hint; verification continues to open the requested path.
    fn resolve_verify_file(&mut self, path: &Path) -> String {
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(path);
        self.resolve(directory)
    }

    pub(super) fn stats(&self) -> (usize, usize) {
        (self.hits, self.misses)
    }
}

impl Default for ResourceRequest {
    fn default() -> Self {
        Self {
            run: RunClass::Blocking,
            cpu_on_async: false,
            hdiff_decoder_start: false,
            network: None,
            read_volumes: Vec::new(),
            write_volumes: Vec::new(),
            metadata_volumes: Vec::new(),
            archive_save_volumes: Vec::new(),
            archive_commit_volumes: Vec::new(),
            extract: false,
            mutation_paths: Vec::new(),
            storage_reservations: Vec::new(),
            service_estimate: ServiceEstimate::default(),
            priority_cost: 0,
            reuse_probe: false,
            reuse_commit: false,
        }
    }
}

#[cfg(test)]
pub(super) fn task_resources(task: &Task) -> ResourceRequest {
    task_resources_cached(task, &mut VolumeKeyCache::default(), None)
}

impl ResourceRequest {
    pub(super) fn uses_cpu(&self) -> bool {
        self.run == RunClass::Cpu || self.cpu_on_async
    }
}

pub(super) fn task_resources_cached(
    task: &Task,
    volumes: &mut VolumeKeyCache,
    direct_write_root: Option<&Path>,
) -> ResourceRequest {
    let mut request = ResourceRequest {
        run: run_class(task),
        ..ResourceRequest::default()
    };
    request.service_estimate = task_service_estimate(task);
    match task {
        Task::FetchArchiveRange {
            request: range,
            priority,
            ..
        } => {
            request.network = Some(match priority {
                ArchiveRangePriority::ExtractionCritical => NetworkClass::Archive,
                ArchiveRangePriority::RetentionBackground => NetworkClass::ArchiveBackground,
            });
            route_archive_range_write(&mut request, range, volumes);
        }
        Task::FetchArchiveRepairFile { repair } => {
            request.network = Some(NetworkClass::Archive);
            if let Ok(ranges) = repair
                .work
                .layout
                .missing_range_requests([repair.source_range.clone()])
            {
                for range in ranges {
                    route_archive_range_write(&mut request, &range, volumes);
                }
            }
        }
        Task::ExtractArchiveRepairFile { repair } => {
            request.read_volumes.extend(
                repair
                    .work
                    .paths_for_indices(&repair.volume_indices)
                    .iter()
                    .map(|path| volume_key(volumes, path)),
            );
            let destination_volume = volume_key(volumes, &repair.dest);
            request.write_volumes.push(destination_volume.clone());
            let direct = crate::task_pool::fs_ops::path_safety::archive_direct_destination(
                direct_write_root.filter(|root| repair.work.dest == *root),
                &repair.logical_path,
                repair
                    .work
                    .expected_files
                    .get(&repair.logical_path.to_ascii_lowercase()),
            )
            .is_some_and(|path| path == repair.dest);
            if direct {
                reserve_storage(&mut request, &repair.dest, repair.expected_size, volumes);
            } else {
                let staging_volume = volume_key(volumes, &repair.staging_dir);
                request.write_volumes.push(staging_volume.clone());
                reserve_storage(
                    &mut request,
                    &repair.staging_dir,
                    repair.expected_size,
                    volumes,
                );
                if staging_volume != destination_volume {
                    reserve_storage(&mut request, &repair.dest, repair.expected_size, volumes);
                }
            }
            request.mutation_paths.push(path_key(&repair.dest));
            // A successful archive repair retires the direct-download partial.
            if let Ok(part_path) =
                crate::task_pool::fs_ops::make_partial_download_path(&repair.dest)
            {
                request.mutation_paths.push(path_key(&part_path));
            }
            request.extract = true;
        }
        Task::Verify { path, on_fail, .. } => {
            request.read_volumes.push(volumes.resolve_verify_file(path));
            if on_fail.is_some() {
                route_partial_retirement(&mut request, path);
            }
        }
        Task::VerifyMetadata { path, on_fail, .. } => {
            request.metadata_volumes.push(volume_key(volumes, path));
            if on_fail.is_some() {
                route_partial_retirement(&mut request, path);
            }
        }
        Task::Download {
            dest,
            expected_size,
            transfer_class,
            resume,
            ..
        } => {
            let volume = volume_key(volumes, dest);
            if resume.is_some() {
                request.network = Some(match transfer_class {
                    TransferClass::General => NetworkClass::General,
                    TransferClass::Vfs => NetworkClass::Vfs,
                });
                request.write_volumes.push(volume);
                if let (Some(expected_size), Some(resume)) = (expected_size, resume.as_ref()) {
                    reserve_storage(
                        &mut request,
                        dest,
                        resume.remaining_bytes(*expected_size),
                        volumes,
                    );
                }
            } else {
                request.read_volumes.push(volume.clone());
                request.metadata_volumes.push(volume);
            }
            request.mutation_paths.push(path_key(dest));
            // Preparation may discard or promote a partial before transfer.
            if let Ok(part_path) = crate::task_pool::fs_ops::make_partial_download_path(dest) {
                request.mutation_paths.push(path_key(&part_path));
            }
        }
        Task::VerifyReuseVolume { candidates, .. } => {
            if let Some(path) = candidates.first() {
                request.read_volumes.push(volume_key(volumes, path));
            }
            request.reuse_probe = true;
        }
        Task::ReuseFile {
            source,
            copy_only,
            dest,
            expected_size,
            ..
        } => {
            route_partial_retirement(&mut request, dest);
            if *copy_only {
                request.read_volumes.push(volume_key(volumes, source));
                request.write_volumes.push(volume_key(volumes, dest));
                reserve_storage(&mut request, dest, *expected_size, volumes);
                request.mutation_paths.push(path_key(dest));
            } else {
                let volume = volume_key(volumes, dest);
                request.read_volumes.push(volume.clone());
                request.metadata_volumes.push(volume);
                request.mutation_paths.push(path_key(dest));
                request.reuse_commit = true;
            }
        }
        Task::OpenArchive { source, .. } => match source {
            ArchiveSource::Remote(parts) => {
                for part in parts {
                    let volume = volume_key(volumes, &part.dest);
                    request.read_volumes.push(volume.clone());
                    request.metadata_volumes.push(volume);
                    request.mutation_paths.push(path_key(&part.dest));
                }
            }
            ArchiveSource::Local(volume_paths) => {
                for volume_path in volume_paths {
                    let volume = volume_key(volumes, volume_path);
                    request.read_volumes.push(volume.clone());
                    request.metadata_volumes.push(volume);
                }
            }
        },
        Task::DiscoverArchiveDirectory {
            work,
            required_range,
        } => {
            let mut indices = work
                .layout
                .volume_indices_for_range(work.layout.tail_probe_range());
            if let Some(range) = required_range {
                indices.extend(work.layout.volume_indices_for_range(range.clone()));
                indices.sort_unstable();
                indices.dedup();
            }
            request.read_volumes.extend(
                work.paths_for_indices(&indices)
                    .iter()
                    .map(|path| volume_key(volumes, path)),
            );
        }
        Task::InspectArchiveIndex { work, directory } => {
            let mut indices = work
                .layout
                .volume_indices_for_range(directory.central_directory.clone());
            indices.extend(
                work.layout
                    .volume_indices_for_range(directory.end_records.clone()),
            );
            indices.sort_unstable();
            indices.dedup();
            request.read_volumes.extend(
                work.paths_for_indices(&indices)
                    .iter()
                    .map(|path| volume_key(volumes, path)),
            );
        }
        Task::ReadArchiveControls {
            work,
            archive_index,
        } => {
            let indices = crate::download::extractor::MultiVolumeExtractor::control_volume_indices(
                archive_index,
            );
            request.read_volumes.extend(
                work.paths_for_indices(&indices)
                    .iter()
                    .map(|path| volume_key(volumes, path)),
            );
            request.read_volumes.push(volume_key(volumes, &work.dest));
            let staging_parent = work
                .patch_options
                .work_dir
                .as_deref()
                .or_else(|| work.dest.parent())
                .unwrap_or(work.dest.as_path());
            request
                .metadata_volumes
                .push(volume_key(volumes, staging_parent));
        }
        Task::ProbePatchArtifact {
            patch_check,
            probe_index,
        } => {
            if let Some(path) = patch_check.probe_path(*probe_index) {
                request.read_volumes.push(volume_key(volumes, path));
            }
        }
        Task::MeasurePatchRelocation { patch_check } => {
            if let Some(path) = patch_check.relocation_root() {
                request.read_volumes.push(volume_key(volumes, path));
            }
        }
        Task::SavePatchPlan { work, .. } => {
            request.read_volumes.push(volume_key(volumes, &work.dest));
            let staging_parent = work
                .patch_options
                .work_dir
                .as_deref()
                .or_else(|| work.dest.parent())
                .unwrap_or(work.dest.as_path());
            request
                .metadata_volumes
                .push(volume_key(volumes, staging_parent));
        }
        Task::ExtractArchiveShard { shard } => {
            request.read_volumes.extend(
                shard
                    .work
                    .paths_for_indices(&shard.volume_indices)
                    .iter()
                    .map(|path| volume_key(volumes, path)),
            );
            let staging_volume = volume_key(volumes, &shard.staging_dir);
            if shard.direct_commit.is_some() {
                let mut peak_cross_volume_staging_bytes = 0u64;
                let mut destination_totals = BTreeMap::<String, (PathBuf, u64)>::new();
                for entry_index in &shard.entries {
                    let name = shard
                        .archive_index
                        .archive
                        .name_for_index(*entry_index)
                        .expect("validated archive index is missing an entry name");
                    if name.ends_with('/') {
                        continue;
                    }
                    let relative = safe_relative_archive_path(name)
                        .expect("validated archive index contains an unsafe entry path");
                    let normalized = crate::download::extractor::normalized_archive_name(name)
                        .expect("validated archive index contains an unsafe entry name");
                    let expected = shard
                        .work
                        .expected_files
                        .get(&normalized.to_ascii_lowercase());
                    let destination = expected.map_or_else(
                        || shard.work.dest.join(relative),
                        |entry| shard.work.dest.join(&entry.path),
                    );
                    let destination_volume = volume_key(volumes, &destination);
                    let direct = crate::task_pool::fs_ops::path_safety::archive_direct_destination(
                        direct_write_root.filter(|root| shard.work.dest == *root),
                        &normalized,
                        expected,
                    )
                    .is_some();
                    let cross_volume = staging_volume != destination_volume;
                    accumulate_storage(
                        &mut destination_totals,
                        &destination,
                        shard.archive_index.entry_sizes[*entry_index],
                        volumes,
                    );
                    if direct {
                        request.write_volumes.push(destination_volume);
                    } else {
                        request.write_volumes.push(staging_volume.clone());
                        if cross_volume {
                            peak_cross_volume_staging_bytes = peak_cross_volume_staging_bytes
                                .max(shard.archive_index.entry_sizes[*entry_index]);
                            request.read_volumes.push(staging_volume.clone());
                            request.read_volumes.push(destination_volume.clone());
                            request.write_volumes.push(destination_volume.clone());
                        } else {
                            request.metadata_volumes.push(destination_volume.clone());
                        }
                        request
                            .archive_commit_volumes
                            .push((destination_volume, cross_volume));
                    }
                    request.mutation_paths.push(path_key(&destination));
                }
                reserve_storage(
                    &mut request,
                    &shard.staging_dir,
                    peak_cross_volume_staging_bytes,
                    volumes,
                );
                for (_, (path, bytes)) in destination_totals {
                    reserve_storage(&mut request, &path, bytes, volumes);
                }
            } else {
                request.write_volumes.push(staging_volume);
                let staged_bytes = shard.entries.iter().fold(0u64, |total, index| {
                    total.saturating_add(shard.archive_index.entry_sizes[*index])
                });
                reserve_storage(&mut request, &shard.staging_dir, staged_bytes, volumes);
            }
            request.extract = true;
        }
        Task::RetainArchiveVolume { work, volume_index } => {
            let full_volume_is_ready = work
                .layout
                .volume_range(*volume_index)
                .is_some_and(|range| work.layout.range_is_available(&range));
            if let Some(path) = work.layout.path(*volume_index) {
                let volume = volume_key(volumes, path);
                if full_volume_is_ready {
                    request.read_volumes.push(volume);
                } else {
                    request.metadata_volumes.push(volume);
                }
            }
            if full_volume_is_ready {
                if let Some(part) = work.parts.get(*volume_index) {
                    let volume = volume_key(volumes, &part.dest);
                    request.write_volumes.push(volume.clone());
                    request.archive_save_volumes.push(volume);
                    reserve_storage(&mut request, &part.dest, part.expected_size, volumes);
                    request.mutation_paths.push(path_key(&part.dest));
                }
            }
        }
        Task::FinishArchive { work } => {
            if let Some(prepared) = work
                .prepared
                .lock()
                .unwrap()
                .as_ref()
                .filter(|prepared| prepared.patch_plan.is_none())
            {
                let staging_volume = volume_key(volumes, &prepared.staging_dir);
                let mut destination_totals = BTreeMap::<String, (PathBuf, u64)>::new();
                request.metadata_volumes.push(staging_volume.clone());
                request.mutation_paths.push(path_key(&prepared.staging_dir));
                for relative in &prepared.deferred_commit_paths {
                    let destination = work.dest.join(relative);
                    let destination_volume = volume_key(volumes, &destination);
                    let cross_volume = staging_volume != destination_volume;
                    if cross_volume {
                        request.read_volumes.push(staging_volume.clone());
                        request.read_volumes.push(destination_volume.clone());
                        request.write_volumes.push(destination_volume.clone());
                        let source = prepared.staging_dir.join(relative);
                        accumulate_storage(
                            &mut destination_totals,
                            &destination,
                            existing_file_len(&source),
                            volumes,
                        );
                    } else {
                        request.metadata_volumes.push(destination_volume.clone());
                    }
                    request
                        .archive_commit_volumes
                        .push((destination_volume, cross_volume));
                    request.mutation_paths.push(path_key(&destination));
                }
                for (_, (path, bytes)) in destination_totals {
                    reserve_storage(&mut request, &path, bytes, volumes);
                }
            }
        }
        Task::PreparePatchApply { patch } => {
            route_prepare_patch_apply(&mut request, patch.plan(), volumes);
        }
        Task::ApplyPatchEntry { patch, entry_index } => {
            if let Some(entry) = patch.entry(*entry_index) {
                match &entry.source {
                    crate::PlannedPatchSource::AlreadyPresent => {
                        request
                            .read_volumes
                            .push(volume_key(volumes, &entry.destination));
                    }
                    crate::PlannedPatchSource::Local { payload } => {
                        let source = patch.plan().stage_root.join(payload);
                        request.read_volumes.push(volume_key(volumes, &source));
                        request
                            .write_volumes
                            .push(volume_key(volumes, &entry.destination));
                        reserve_storage(
                            &mut request,
                            &entry.destination,
                            entry.expected_size,
                            volumes,
                        );
                    }
                    crate::PlannedPatchSource::Hdiff { base, .. } => {
                        request.read_volumes.push(volume_key(volumes, base));
                        request
                            .read_volumes
                            .push(volume_key(volumes, &entry.destination));
                        let temp_root = patch
                            .plan()
                            .work_dir
                            .as_deref()
                            .unwrap_or(&entry.destination);
                        request
                            .metadata_volumes
                            .push(volume_key(volumes, temp_root));
                    }
                }
                request.mutation_paths.push(path_key(&entry.destination));
            }
        }
        Task::DecodeHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
            #[cfg(feature = "hdiff-patch")]
            checkpoint,
            ..
        } => {
            request.cpu_on_async = true;
            #[cfg(feature = "hdiff-patch")]
            {
                request.hdiff_decoder_start = checkpoint.is_initial();
            }
            if let Some(entry) = patch.entry(*entry_index) {
                if let crate::PlannedPatchSource::Hdiff { base, payload, .. } = &entry.source {
                    request.read_volumes.push(volume_key(volumes, base));
                    request
                        .read_volumes
                        .push(volume_key(volumes, &patch.plan().stage_root.join(payload)));
                }
                request
                    .write_volumes
                    .push(volume_key(volumes, prepared.path()));
                request.mutation_paths.push(path_key(prepared.path()));
                // The initial allocation needs the whole output. Confirmed
                // allocation is already reflected in physical free space.
                // Subsequent writes still acquire volume write pressure.
                #[cfg(feature = "hdiff-patch")]
                let preallocated = checkpoint.has_preallocated_output();
                #[cfg(not(feature = "hdiff-patch"))]
                let preallocated = false;
                let bytes = if request.hdiff_decoder_start {
                    entry.expected_size
                } else if preallocated {
                    0
                } else {
                    request.service_estimate.storage_write_bytes
                };
                reserve_storage(&mut request, prepared.path(), bytes, volumes);
            }
        }
        Task::CommitHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
        } => {
            if let Some(entry) = patch.entry(*entry_index) {
                let prepared_volume = volume_key(volumes, prepared.path());
                request.read_volumes.push(prepared_volume.clone());
                // The continuation owner removes the prepared temporary before
                // the WorkUnit returns, so phase B needs metadata authority on
                // the prepared volume as well as read authority.
                request.metadata_volumes.push(prepared_volume);
                if prepared.copy_to_destination_temp() {
                    request
                        .write_volumes
                        .push(volume_key(volumes, &entry.destination));
                    reserve_storage(
                        &mut request,
                        &entry.destination,
                        entry.expected_size,
                        volumes,
                    );
                } else {
                    request
                        .metadata_volumes
                        .push(volume_key(volumes, &entry.destination));
                }
                request.mutation_paths.push(path_key(&entry.destination));
            }
        }
        Task::ReleasePatchBase { base, .. } => {
            request.metadata_volumes.push(volume_key(volumes, base));
            request.mutation_paths.push(path_key(base));
        }
        Task::ApplyPatchDeletes { patch } => {
            for relative in &patch.plan().delete_paths {
                let path = physical_patch_path(patch.plan(), relative);
                request.metadata_volumes.push(volume_key(volumes, &path));
                request.mutation_paths.push(path_key(&path));
            }
        }
        Task::CommitPatchDeferred { patch } => {
            let plan = patch.plan();
            request
                .metadata_volumes
                .push(volume_key(volumes, &plan.stage_root));
            request.mutation_paths.push(path_key(&plan.stage_root));
            let mut destination_totals = BTreeMap::<String, (PathBuf, u64)>::new();
            let deferred_root =
                crate::griffr_patch_path(&plan.install_root).join(crate::PATCH_DEFERRED_DIR);
            for relative in &plan.deferred_paths {
                let source = deferred_root.join(relative);
                let source_volume = volume_key(volumes, &source);
                request.read_volumes.push(source_volume.clone());
                request.mutation_paths.push(path_key(&source));
                let target = plan.install_root.join(relative);
                let destination_volume = volume_key(volumes, &target);
                request.write_volumes.push(destination_volume.clone());
                if source_volume != destination_volume {
                    accumulate_storage(
                        &mut destination_totals,
                        &target,
                        existing_file_len(&source),
                        volumes,
                    );
                }
                request.mutation_paths.push(path_key(&target));
            }
            for (_, (path, bytes)) in destination_totals {
                reserve_storage(&mut request, &path, bytes, volumes);
            }
        }
        Task::CleanPatchApply { patch, .. } => {
            let plan = patch.plan();
            let patch_root = crate::griffr_patch_path(&plan.install_root);
            request
                .metadata_volumes
                .push(volume_key(volumes, &patch_root));
            request.mutation_paths.push(path_key(&patch_root));
            if plan.is_extracted_manifest() {
                for name in [
                    crate::PATCH_MANIFEST_NAME,
                    crate::DELETE_FILES_MANIFEST_NAME,
                ] {
                    request
                        .mutation_paths
                        .push(path_key(&plan.install_root.join(name)));
                }
            }
        }
        Task::CleanupArchive { work } => {
            request.metadata_volumes.extend(
                work.layout
                    .paths()
                    .iter()
                    .map(|path| volume_key(volumes, path)),
            );
        }
        Task::ApplyExtractedVfsPatchManifest { install_root } => {
            request.read_volumes.push(volume_key(volumes, install_root));
        }
        Task::ApplyDeleteManifest { install_root } => {
            request
                .metadata_volumes
                .push(volume_key(volumes, install_root));
            request.mutation_paths.push(path_key(install_root));
        }
        Task::RepairFile { .. } => {}
    }
    request.priority_cost = task_priority_cost(task);
    normalize_volumes(&mut request);
    request
}

fn route_partial_retirement(request: &mut ResourceRequest, dest: &Path) {
    if let Ok(part_path) = crate::task_pool::fs_ops::make_partial_download_path(dest) {
        request.mutation_paths.push(path_key(&part_path));
    }
}

fn route_archive_range_write(
    request: &mut ResourceRequest,
    range: &crate::download::extractor::ArchiveRangeRequest,
    volumes: &mut VolumeKeyCache,
) {
    let part_path = range.cache_path.with_extension("range.part");
    request.write_volumes.push(volume_key(volumes, &part_path));
    request.mutation_paths.push(path_key(&part_path));
    request.mutation_paths.push(path_key(&range.cache_path));
    reserve_remaining_file(
        request,
        &part_path,
        range.local_range.end - range.local_range.start,
        volumes,
    );
}

fn route_prepare_patch_apply(
    request: &mut ResourceRequest,
    plan: &crate::PatchPlan,
    volumes: &mut VolumeKeyCache,
) {
    request
        .read_volumes
        .push(volume_key(volumes, &plan.stage_root));
    request
        .read_volumes
        .push(volume_key(volumes, &plan.vfs_destination));
    request
        .write_volumes
        .push(volume_key(volumes, &plan.install_root));
    request
        .write_volumes
        .push(volume_key(volumes, &plan.vfs_destination));
    if let Some(work_dir) = plan.work_dir.as_deref() {
        request.write_volumes.push(volume_key(volumes, work_dir));
    }
    request.mutation_paths.push(path_key(&plan.install_root));
    request.mutation_paths.push(path_key(&plan.stage_root));
    request.mutation_paths.push(path_key(&plan.vfs_destination));

    let logical_vfs_root = plan.install_root.join(&plan.vfs_base_path);
    if volume_key(volumes, &logical_vfs_root) != volume_key(volumes, &plan.vfs_destination)
        && std::fs::symlink_metadata(&logical_vfs_root)
            .ok()
            .is_some_and(|metadata| !metadata.file_type().is_symlink())
    {
        if let Ok(bytes) = crate::dir_size_sync(&logical_vfs_root) {
            reserve_storage(request, &plan.vfs_destination, bytes, volumes);
        }
    }

    let mut destination_totals = BTreeMap::<String, (PathBuf, u64)>::new();
    for (source, destination, bytes) in patch_prepare_commit_files(plan) {
        if volume_key(volumes, &source) != volume_key(volumes, &destination) {
            accumulate_storage(&mut destination_totals, &destination, bytes, volumes);
        }
    }
    for (_, (path, bytes)) in destination_totals {
        reserve_storage(request, &path, bytes, volumes);
    }
}

fn patch_prepare_commit_files(plan: &crate::PatchPlan) -> Vec<(PathBuf, PathBuf, u64)> {
    if plan.is_extracted_manifest() {
        return Vec::new();
    }
    let deferred = plan.deferred_paths.iter().cloned().collect::<BTreeSet<_>>();
    let mut files = Vec::new();
    let mut pending = vec![plan.stage_root.clone()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let source = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&source) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                pending.push(source);
                continue;
            }
            if !metadata.is_file() {
                continue;
            }
            let Ok(relative) = source.strip_prefix(&plan.stage_root) else {
                continue;
            };
            if is_patch_control_path(relative) {
                continue;
            }
            let destination = if deferred.contains(relative) {
                crate::griffr_patch_path(&plan.install_root)
                    .join(crate::PATCH_DEFERRED_DIR)
                    .join(relative)
            } else {
                plan.install_root.join(relative)
            };
            files.push((source, destination, metadata.len()));
        }
    }
    files
}

fn is_patch_control_path(relative: &Path) -> bool {
    relative == Path::new(crate::PATCH_MANIFEST_NAME)
        || relative == Path::new(crate::DELETE_FILES_MANIFEST_NAME)
        || relative.starts_with(crate::PATCH_STAGE_DIR)
}

fn reserve_storage(
    request: &mut ResourceRequest,
    path: &Path,
    bytes: u64,
    volumes: &mut VolumeKeyCache,
) {
    if bytes == 0 {
        return;
    }
    request.storage_reservations.push(StorageReservation {
        volume: volume_key(volumes, path),
        probe_path: path.to_path_buf(),
        bytes,
    });
}

fn reserve_remaining_file(
    request: &mut ResourceRequest,
    path: &Path,
    expected_size: u64,
    volumes: &mut VolumeKeyCache,
) {
    reserve_storage(
        request,
        path,
        expected_size.saturating_sub(existing_file_len(path).min(expected_size)),
        volumes,
    );
}

fn accumulate_storage(
    totals: &mut BTreeMap<String, (PathBuf, u64)>,
    path: &Path,
    bytes: u64,
    volumes: &mut VolumeKeyCache,
) {
    if bytes == 0 {
        return;
    }
    let volume = volume_key(volumes, path);
    let entry = totals
        .entry(volume)
        .or_insert_with(|| (path.to_path_buf(), 0));
    entry.1 = entry.1.saturating_add(bytes);
}

fn existing_file_len(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn task_service_estimate(task: &Task) -> ServiceEstimate {
    use crate::download::extractor::MultiVolumeExtractor;

    let mut estimate = ServiceEstimate::default();
    match task {
        Task::FetchArchiveRange { request, .. } => {
            let bytes = request
                .local_range
                .end
                .saturating_sub(request.local_range.start);
            estimate.network_bytes = bytes;
            estimate.storage_write_bytes = bytes;
        }
        Task::FetchArchiveRepairFile { repair } => {
            estimate.network_bytes = repair.source_bytes;
            estimate.storage_write_bytes = repair.source_bytes;
        }
        Task::ExtractArchiveRepairFile { repair } => {
            estimate.cpu_cost = repair.expected_size;
            estimate.storage_read_bytes = repair.source_bytes;
            estimate.storage_write_bytes = repair.expected_size;
        }
        Task::Download {
            expected_size,
            resume,
            ..
        } => {
            if let Some(resume) = resume {
                let bytes = expected_size
                    .map(|size| resume.remaining_bytes(size))
                    .unwrap_or(0);
                estimate.network_bytes = bytes;
                estimate.storage_write_bytes = bytes;
            } else if let Some(bytes) = expected_size {
                // Preparation may hash a partial file before the network phase.
                // Until the partial length is materialized in the task payload,
                // expected_size is a conservative physical-read upper bound.
                estimate.cpu_cost = *bytes;
                estimate.storage_read_bytes = *bytes;
            }
        }
        Task::Verify { expected_size, .. } => {
            let bytes = expected_size.unwrap_or(0);
            estimate.cpu_cost = bytes;
            estimate.storage_read_bytes = bytes;
        }
        Task::VerifyMetadata { .. } => estimate.metadata_ops = 1,
        Task::RepairFile { .. } => {
            // RepairFile is a planning/continuation task; payload work is done
            // by the child task selected at runtime.
            estimate.cpu_cost = 1;
        }
        Task::VerifyReuseVolume { expected_size, .. } => {
            estimate.cpu_cost = *expected_size;
            estimate.storage_read_bytes = *expected_size;
        }
        Task::ReuseFile {
            copy_only,
            expected_size,
            ..
        } => {
            estimate.storage_read_bytes = *expected_size;
            if *copy_only {
                estimate.storage_write_bytes = *expected_size;
            } else {
                estimate.cpu_cost = *expected_size;
                estimate.metadata_ops = 1;
            }
        }
        Task::OpenArchive { .. } => {
            // Opening discovers metadata; full archive size is deliberately not
            // reported as physical I/O because the task does not read it all.
            estimate.metadata_ops = 1;
        }
        Task::DiscoverArchiveDirectory {
            work,
            required_range,
        } => {
            let tail = work.layout.tail_probe_range();
            estimate.storage_read_bytes = tail.end.saturating_sub(tail.start);
            if let Some(range) = required_range {
                estimate.storage_read_bytes = estimate
                    .storage_read_bytes
                    .saturating_add(range.end.saturating_sub(range.start));
            }
        }
        Task::InspectArchiveIndex { directory, .. } => {
            estimate.storage_read_bytes = directory
                .central_directory
                .end
                .saturating_sub(directory.central_directory.start)
                .saturating_add(
                    directory
                        .end_records
                        .end
                        .saturating_sub(directory.end_records.start),
                );
            estimate.cpu_cost = estimate.storage_read_bytes;
        }
        Task::ReadArchiveControls { archive_index, .. } => {
            let indices = MultiVolumeExtractor::control_volume_indices(archive_index);
            estimate.storage_read_bytes =
                MultiVolumeExtractor::source_ranges_for_indices(archive_index, &indices)
                    .into_iter()
                    .fold(0u64, |total, range| {
                        total.saturating_add(range.end.saturating_sub(range.start))
                    });
            estimate.cpu_cost = estimate.storage_read_bytes;
        }
        Task::ProbePatchArtifact {
            patch_check,
            probe_index,
        } => {
            let bytes = patch_check.probe_size(*probe_index).unwrap_or(0);
            estimate.cpu_cost = bytes;
            estimate.storage_read_bytes = bytes;
        }
        Task::MeasurePatchRelocation { .. } => estimate.metadata_ops = 1,
        Task::SavePatchPlan { .. } => estimate.metadata_ops = 1,
        Task::ExtractArchiveShard { shard } => {
            estimate.cpu_cost = shard.estimated_cost;
            estimate.storage_read_bytes = MultiVolumeExtractor::source_ranges_for_indices(
                &shard.archive_index,
                &shard.entries,
            )
            .into_iter()
            .fold(0u64, |total, range| {
                total.saturating_add(range.end.saturating_sub(range.start))
            });
            estimate.storage_write_bytes = shard.entries.iter().fold(0u64, |total, index| {
                total.saturating_add(shard.archive_index.entry_sizes[*index])
            });
        }
        Task::RetainArchiveVolume { work, volume_index } => {
            if work
                .layout
                .volume_range(*volume_index)
                .is_some_and(|range| work.layout.range_is_available(&range))
            {
                let bytes = work
                    .parts
                    .get(*volume_index)
                    .map(|part| part.expected_size)
                    .unwrap_or(0);
                estimate.storage_read_bytes = bytes;
                estimate.storage_write_bytes = bytes;
            } else {
                estimate.metadata_ops = 1;
            }
        }
        Task::FinishArchive { .. } => {
            // Deferred cross-volume commit bytes depend on files materialized by
            // earlier extraction. Routing records the resource vector, but M1
            // leaves this service estimate unknown instead of inventing bytes.
            estimate.metadata_ops = 1;
        }
        Task::PreparePatchApply { .. } => estimate.metadata_ops = 1,
        Task::ApplyPatchEntry { patch, entry_index } => {
            if let Some(entry) = patch.entry(*entry_index) {
                let base_bytes = match &entry.source {
                    crate::PlannedPatchSource::Hdiff { base_size, .. } => *base_size,
                    _ => 0,
                };
                estimate.storage_read_bytes = entry.expected_size.saturating_add(base_bytes);
                estimate.cpu_cost = estimate.storage_read_bytes;
                if matches!(entry.source, crate::PlannedPatchSource::Local { .. }) {
                    estimate.storage_write_bytes = entry.expected_size;
                }
            }
        }
        Task::DecodeHdiffPatchEntry {
            patch,
            entry_index,
            #[cfg(feature = "hdiff-patch")]
            checkpoint,
            ..
        } => {
            #[cfg(feature = "hdiff-patch")]
            let written = checkpoint.written();
            #[cfg(not(feature = "hdiff-patch"))]
            let written = 0;
            if let Some(entry) = patch.entry(*entry_index) {
                let bytes = entry
                    .expected_size
                    .saturating_sub(written)
                    .min(patch.hdiff_budget() as u64);
                estimate.storage_read_bytes = bytes;
                estimate.storage_write_bytes = bytes;
                estimate.cpu_cost = bytes;
                estimate.metadata_ops = 3;
            }
        }
        Task::CommitHdiffPatchEntry {
            patch,
            entry_index,
            prepared,
        } => {
            if let Some(entry) = patch.entry(*entry_index) {
                estimate.storage_read_bytes = entry.expected_size;
                estimate.cpu_cost = entry.expected_size;
                estimate.metadata_ops = 3;
                if prepared.copy_to_destination_temp() {
                    estimate.storage_write_bytes = entry.expected_size;
                }
            }
        }
        Task::ReleasePatchBase { .. } => estimate.metadata_ops = 1,
        Task::ApplyPatchDeletes { patch } => {
            estimate.metadata_ops =
                u32::try_from(patch.plan().delete_paths.len()).unwrap_or(u32::MAX);
        }
        Task::CommitPatchDeferred { patch } => {
            let plan = patch.plan();
            let deferred_root =
                crate::griffr_patch_path(&plan.install_root).join(crate::PATCH_DEFERRED_DIR);
            let bytes = plan.deferred_paths.iter().fold(0u64, |total, relative| {
                total.saturating_add(existing_file_len(&deferred_root.join(relative)))
            });
            estimate.storage_read_bytes = bytes;
            estimate.storage_write_bytes = bytes;
        }
        Task::CleanPatchApply { .. } | Task::CleanupArchive { .. } => {
            estimate.metadata_ops = 1;
        }
        Task::ApplyExtractedVfsPatchManifest { .. } => {
            // Exact file bytes depend on an on-disk manifest read during the
            // task. Keep bytes unknown; routing still exposes volume lanes.
            estimate.metadata_ops = 1;
        }
        Task::ApplyDeleteManifest { .. } => estimate.metadata_ops = 1,
    }
    estimate
}

fn task_priority_cost(task: &Task) -> u64 {
    match task {
        Task::FetchArchiveRange { request, .. } => {
            request.local_range.end - request.local_range.start
        }
        Task::FetchArchiveRepairFile { repair } => repair.source_bytes,
        Task::ExtractArchiveRepairFile { repair } => repair.expected_size,
        Task::Download { expected_size, .. } | Task::Verify { expected_size, .. } => {
            expected_size.unwrap_or(0)
        }
        Task::VerifyMetadata { .. } => 0,
        Task::RepairFile { expected_size, .. }
        | Task::VerifyReuseVolume { expected_size, .. }
        | Task::ReuseFile { expected_size, .. } => *expected_size,
        Task::ProbePatchArtifact {
            patch_check,
            probe_index,
        } => patch_check.probe_size(*probe_index).unwrap_or(0),
        Task::ExtractArchiveShard { shard } => shard.estimated_cost,
        Task::ApplyPatchEntry { patch, entry_index }
        | Task::DecodeHdiffPatchEntry {
            patch, entry_index, ..
        }
        | Task::CommitHdiffPatchEntry {
            patch, entry_index, ..
        } => patch
            .entry(*entry_index)
            .map(|entry| entry.expected_size)
            .unwrap_or(0),
        Task::RetainArchiveVolume { work, volume_index } => work
            .parts
            .get(*volume_index)
            .map(|part| part.expected_size)
            .unwrap_or(0),
        Task::OpenArchive { source, .. } => match source {
            ArchiveSource::Remote(parts) => parts
                .iter()
                .filter_map(|part| std::fs::metadata(&part.dest).ok())
                .filter(|metadata| metadata.is_file())
                .map(|metadata| metadata.len())
                .sum(),
            ArchiveSource::Local(volumes) => volumes
                .iter()
                .filter_map(|path| std::fs::metadata(path).ok())
                .filter(|metadata| metadata.is_file())
                .map(|metadata| metadata.len())
                .sum(),
        },
        Task::DiscoverArchiveDirectory { .. }
        | Task::InspectArchiveIndex { .. }
        | Task::ReadArchiveControls { .. }
        | Task::MeasurePatchRelocation { .. }
        | Task::SavePatchPlan { .. }
        | Task::FinishArchive { .. }
        | Task::PreparePatchApply { .. }
        | Task::ReleasePatchBase { .. }
        | Task::ApplyPatchDeletes { .. }
        | Task::CommitPatchDeferred { .. }
        | Task::CleanPatchApply { .. }
        | Task::CleanupArchive { .. }
        | Task::ApplyExtractedVfsPatchManifest { .. }
        | Task::ApplyDeleteManifest { .. } => 0,
    }
}

pub(super) fn run_class(task: &Task) -> RunClass {
    match task {
        Task::Download { resume, .. } => {
            if resume.is_some() {
                RunClass::AsyncIo
            } else {
                RunClass::Cpu
            }
        }
        Task::FetchArchiveRepairFile { .. }
        | Task::FetchArchiveRange { .. }
        | Task::ReuseFile {
            copy_only: true, ..
        }
        | Task::ApplyDeleteManifest { .. }
        | Task::DecodeHdiffPatchEntry { .. } => RunClass::AsyncIo,
        Task::Verify { .. }
        | Task::ReuseFile {
            copy_only: false, ..
        }
        | Task::RepairFile { .. }
        | Task::VerifyReuseVolume { .. }
        | Task::ProbePatchArtifact { .. }
        | Task::ApplyExtractedVfsPatchManifest { .. } => RunClass::Cpu,
        Task::ApplyPatchEntry { patch, entry_index } => patch
            .entry(*entry_index)
            .map(|entry| match &entry.source {
                crate::PlannedPatchSource::Local { .. } => RunClass::Cpu,
                crate::PlannedPatchSource::AlreadyPresent
                | crate::PlannedPatchSource::Hdiff { .. } => RunClass::Cpu,
            })
            .unwrap_or(RunClass::Blocking),
        Task::CommitHdiffPatchEntry { .. } => RunClass::Cpu,
        Task::VerifyMetadata { .. }
        | Task::ExtractArchiveRepairFile { .. }
        | Task::OpenArchive { .. }
        | Task::DiscoverArchiveDirectory { .. }
        | Task::InspectArchiveIndex { .. }
        | Task::ReadArchiveControls { .. }
        | Task::MeasurePatchRelocation { .. }
        | Task::SavePatchPlan { .. }
        | Task::ExtractArchiveShard { .. }
        | Task::RetainArchiveVolume { .. }
        | Task::FinishArchive { .. }
        | Task::PreparePatchApply { .. }
        | Task::ReleasePatchBase { .. }
        | Task::ApplyPatchDeletes { .. }
        | Task::CommitPatchDeferred { .. }
        | Task::CleanPatchApply { .. }
        | Task::CleanupArchive { .. } => RunClass::Blocking,
    }
}

fn normalize_volumes(request: &mut ResourceRequest) {
    let writes = request.write_volumes.drain(..).collect::<BTreeSet<_>>();
    let metadata = request
        .metadata_volumes
        .drain(..)
        .filter(|volume| !writes.contains(volume))
        .collect::<BTreeSet<_>>();
    let reads = request.read_volumes.drain(..).collect::<BTreeSet<_>>();
    let savers = request
        .archive_save_volumes
        .drain(..)
        .collect::<BTreeSet<_>>();
    let commits = request
        .archive_commit_volumes
        .drain(..)
        .collect::<BTreeSet<_>>();
    let mutations = request.mutation_paths.drain(..).collect::<BTreeSet<_>>();
    let mut storage = BTreeMap::<String, (PathBuf, u64)>::new();
    for reservation in request.storage_reservations.drain(..) {
        let entry = storage
            .entry(reservation.volume)
            .or_insert((reservation.probe_path, 0));
        entry.1 = entry.1.saturating_add(reservation.bytes);
    }
    request.write_volumes.extend(writes);
    request.metadata_volumes.extend(metadata);
    request.read_volumes.extend(reads);
    request.archive_save_volumes.extend(savers);
    request.archive_commit_volumes.extend(commits);
    request.mutation_paths.extend(mutations);
    request.storage_reservations.extend(storage.into_iter().map(
        |(volume, (probe_path, bytes))| StorageReservation {
            volume,
            probe_path,
            bytes,
        },
    ));
}

fn physical_patch_path(plan: &crate::PatchPlan, relative: &Path) -> std::path::PathBuf {
    let logical_vfs_root = plan.install_root.join(&plan.vfs_base_path);
    if plan.vfs_destination != logical_vfs_root {
        if let Ok(vfs_relative) = relative.strip_prefix(&plan.vfs_base_path) {
            return plan.vfs_destination.join(vfs_relative);
        }
    }
    plan.install_root.join(relative)
}

fn volume_key(volumes: &mut VolumeKeyCache, path: &Path) -> String {
    volumes.resolve(path)
}

fn path_key(path: &Path) -> String {
    crate::artifact::physical_path_key(path)
}

pub(super) fn task_path(task: &Task) -> String {
    match task {
        Task::FetchArchiveRepairFile { repair } | Task::ExtractArchiveRepairFile { repair } => {
            repair.logical_path.clone()
        }
        Task::OpenArchive { base_name, .. } => base_name.clone(),
        Task::ProbePatchArtifact {
            patch_check,
            probe_index,
        } => patch_check
            .probe_path(*probe_index)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| format!("patch-probe-{probe_index}")),
        Task::MeasurePatchRelocation { patch_check } => patch_check
            .relocation_root()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "patch-relocation".to_string()),
        Task::DiscoverArchiveDirectory { work, .. }
        | Task::InspectArchiveIndex { work, .. }
        | Task::ReadArchiveControls { work, .. }
        | Task::SavePatchPlan { work, .. }
        | Task::RetainArchiveVolume { work, .. }
        | Task::FinishArchive { work }
        | Task::CleanupArchive { work } => work.base_name.clone(),
        Task::ExtractArchiveShard { shard } => shard.work.base_name.clone(),
        Task::FetchArchiveRange { work, request, .. } => format!(
            "{}#volume-{:03}:{}-{}",
            work.base_name,
            request.volume_index + 1,
            request.local_range.start,
            request.local_range.end
        ),
        Task::Download { logical_path, .. }
        | Task::Verify { logical_path, .. }
        | Task::VerifyMetadata { logical_path, .. }
        | Task::RepairFile { logical_path, .. }
        | Task::VerifyReuseVolume { logical_path, .. }
        | Task::ReuseFile { logical_path, .. } => logical_path.clone(),
        Task::PreparePatchApply { patch }
        | Task::ApplyPatchDeletes { patch }
        | Task::CommitPatchDeferred { patch } => patch.plan().install_root.display().to_string(),
        Task::ApplyPatchEntry { patch, entry_index }
        | Task::DecodeHdiffPatchEntry {
            patch, entry_index, ..
        }
        | Task::CommitHdiffPatchEntry {
            patch, entry_index, ..
        } => patch
            .entry(*entry_index)
            .map(|entry| entry.destination.display().to_string())
            .unwrap_or_else(|| format!("patch-entry-{entry_index}")),
        Task::ReleasePatchBase { base, .. } => base.display().to_string(),
        Task::CleanPatchApply { patch, .. } => patch.plan().stage_root.display().to_string(),
        Task::ApplyExtractedVfsPatchManifest { install_root }
        | Task::ApplyDeleteManifest { install_root } => install_root.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        normalize_volumes, patch_prepare_commit_files, route_archive_range_write, task_resources,
        task_resources_cached, NetworkClass, ResourceRequest, RunClass, StorageReservation,
        VolumeKeyCache,
    };
    use crate::download::extractor::ArchiveRangeRequest;
    use crate::task_pool::types::{
        ArchiveRepairSession, DownloadResumeState, PatchApplyWork, PreparedHdiffPatchOutput,
    };
    use crate::task_pool::{Task, TransferClass};
    use crate::{
        griffr_patch_path, PatchPlan, PlannedPatchEntry, PlannedPatchSource, PATCH_DEFERRED_DIR,
        PATCH_STAGE_DIR,
    };
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use std::sync::Arc;

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn mutation_path_keys_preserve_case_on_case_sensitive_platforms() {
        assert_ne!(
            super::path_key(std::path::Path::new("Data")),
            super::path_key(std::path::Path::new("data"))
        );
    }

    fn reuse_task(copy_only: bool) -> Task {
        Task::ReuseFile {
            source: PathBuf::from("volume-a/source.bin"),
            copy_only,
            remaining_source_candidates: Vec::new(),
            dest: PathBuf::from("volume-a/dest.bin"),
            logical_path: "volume-a/dest.bin".to_string(),
            expected_hash: "00000000000000000000000000000000".to_string().into(),
            expected_size: 1,
            download_url: None,
            allow_copy_fallback: true,
            verify_destination_fallback: false,
            retry_count: 0,
            transfer_class: TransferClass::General,
            archive_repair: None,
        }
    }

    fn hdiff_patch_work(root: &std::path::Path, work_dir: Option<PathBuf>) -> Arc<PatchApplyWork> {
        let install_root = root.join("install");
        let stage_root = root.join("stage");
        let vfs_base_path = PathBuf::from("Game_Data/StreamingAssets/VFS");
        let vfs_destination = install_root.join(&vfs_base_path);
        let entry = PlannedPatchEntry {
            name: "output.bin".to_string(),
            destination: vfs_destination.join("output.bin"),
            expected_md5: "00".repeat(16),
            expected_size: 64,
            source: PlannedPatchSource::Hdiff {
                base: vfs_destination.join("base.bin"),
                payload: PathBuf::from("patch/output.hdiff"),
                base_md5: "11".repeat(16),
                base_size: 32,
            },
        };
        PatchApplyWork::new(PatchPlan {
            schema_version: PatchPlan::SCHEMA_VERSION,
            install_root,
            stage_root,
            vfs_base_path,
            vfs_destination,
            work_dir,
            entries: vec![entry],
            delete_paths: Vec::new(),
            deferred_paths: Vec::new(),
        })
    }

    #[test]
    fn hdiff_prepare_workunit_does_not_hold_destination_write_with_external_work_dir() {
        let temp = tempfile::tempdir().unwrap();
        let work_dir = temp.path().join("work");
        let patch = hdiff_patch_work(temp.path(), Some(work_dir.clone()));
        let resources = task_resources(&Task::ApplyPatchEntry {
            patch: patch.clone(),
            entry_index: 0,
        });

        assert_eq!(resources.run, RunClass::Cpu);
        assert!(resources.storage_reservations.is_empty());
        assert!(resources.write_volumes.is_empty());
        assert_eq!(resources.service_estimate.storage_write_bytes, 0);
        #[cfg(feature = "hdiff-patch")]
        {
            let output = work_dir.join("prepared.tmp");
            let resources = task_resources(&Task::DecodeHdiffPatchEntry {
                patch: patch.clone(),
                entry_index: 0,
                prepared: PreparedHdiffPatchOutput::new(output.clone(), true),
                checkpoint: Default::default(),
                retained: None,
            });
            assert_eq!(resources.run, RunClass::AsyncIo);
            assert!(resources.uses_cpu());
            assert!(resources.hdiff_decoder_start);
            assert_eq!(resources.storage_reservations[0].probe_path, output);
            assert_eq!(resources.storage_reservations[0].bytes, 64);
            assert_eq!(resources.service_estimate.storage_write_bytes, 64);
        }
    }

    #[test]
    fn hdiff_commit_workunit_describes_work_read_and_destination_copy() {
        let temp = tempfile::tempdir().unwrap();
        let work_dir = temp.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let prepared_path = work_dir.join("prepared.tmp");
        std::fs::write(&prepared_path, [0u8; 64]).unwrap();
        let patch = hdiff_patch_work(temp.path(), Some(work_dir));
        let destination = patch.entry(0).unwrap().destination.clone();
        let resources = task_resources(&Task::CommitHdiffPatchEntry {
            patch,
            entry_index: 0,
            prepared: PreparedHdiffPatchOutput::new(prepared_path.clone(), true),
        });

        assert_eq!(resources.run, RunClass::Cpu);
        assert!(resources
            .read_volumes
            .contains(&crate::task_pool::storage_volume_key(&prepared_path)));
        assert_eq!(resources.storage_reservations.len(), 1);
        assert_eq!(resources.storage_reservations[0].probe_path, destination);
        assert_eq!(resources.service_estimate.storage_read_bytes, 64);
        assert_eq!(resources.service_estimate.storage_write_bytes, 64);
    }

    #[test]
    fn hdiff_commit_cleans_candidate_and_keeps_staging_for_the_graph_barrier() {
        let temp = tempfile::tempdir().unwrap();
        let work_dir = temp.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let prepared_path = work_dir.join("prepared.tmp");
        std::fs::write(&prepared_path, [0u8; 64]).unwrap();
        let patch = hdiff_patch_work(temp.path(), Some(work_dir));
        let entry = patch.entry(0).unwrap();
        let payload_path = match &entry.source {
            PlannedPatchSource::Hdiff { payload, .. } => patch.plan().stage_root.join(payload),
            other => panic!("expected HDiff source, got {other:?}"),
        };
        let destination = entry.destination.clone();
        let mut volumes = VolumeKeyCache::default();
        volumes
            .entries
            .insert(prepared_path.clone(), "prepared-volume".to_string());
        volumes
            .entries
            .insert(payload_path.clone(), "payload-volume".to_string());
        volumes
            .entries
            .insert(destination.clone(), "destination-volume".to_string());

        let resources = task_resources_cached(
            &Task::CommitHdiffPatchEntry {
                patch: patch.clone(),
                entry_index: 0,
                prepared: PreparedHdiffPatchOutput::new(prepared_path, true),
            },
            &mut volumes,
            None,
        );

        assert!(resources
            .read_volumes
            .contains(&"prepared-volume".to_string()));
        assert!(resources
            .metadata_volumes
            .contains(&"prepared-volume".to_string()));
        assert!(!resources
            .metadata_volumes
            .contains(&"payload-volume".to_string()));
        volumes.entries.insert(
            patch.plan().stage_root.clone(),
            "payload-volume".to_string(),
        );
        let finish =
            task_resources_cached(&Task::CommitPatchDeferred { patch }, &mut volumes, None);
        assert!(finish
            .metadata_volumes
            .contains(&"payload-volume".to_string()));
        assert!(resources
            .write_volumes
            .contains(&"destination-volume".to_string()));
        assert_eq!(resources.service_estimate.metadata_ops, 3);
    }

    #[test]
    fn hdiff_same_volume_commit_uses_read_plus_metadata_without_second_write_reservation() {
        let temp = tempfile::tempdir().unwrap();
        let patch = hdiff_patch_work(temp.path(), None);
        let destination = patch.entry(0).unwrap().destination.clone();
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        let prepared_path = destination.parent().unwrap().join("prepared.tmp");
        std::fs::write(&prepared_path, [0u8; 64]).unwrap();
        let resources = task_resources(&Task::CommitHdiffPatchEntry {
            patch,
            entry_index: 0,
            prepared: PreparedHdiffPatchOutput::new(prepared_path, false),
        });

        assert_eq!(resources.run, RunClass::Cpu);
        assert!(resources.write_volumes.is_empty());
        assert_eq!(resources.metadata_volumes.len(), 1);
        assert!(resources.storage_reservations.is_empty());
        assert_eq!(resources.service_estimate.storage_read_bytes, 64);
        assert_eq!(resources.service_estimate.storage_write_bytes, 0);
        assert_eq!(resources.service_estimate.metadata_ops, 3);
    }

    #[test]
    fn verify_routing_reuses_parent_directory_volume_key() {
        let temp = tempfile::tempdir().unwrap();
        let mut cache = VolumeKeyCache::default();
        let first = Task::Verify {
            path: temp.path().join("first.bin"),
            logical_path: "first.bin".to_string(),
            expected_hash: "00".repeat(16).into(),
            expected_size: Some(1),
            on_fail: None,
        };
        let second = Task::Verify {
            path: temp.path().join("second.bin"),
            logical_path: "second.bin".to_string(),
            expected_hash: "00".repeat(16).into(),
            expected_size: Some(1),
            on_fail: None,
        };

        let first_resources = task_resources_cached(&first, &mut cache, None);
        let second_resources = task_resources_cached(&second, &mut cache, None);

        assert_eq!(first_resources.read_volumes, second_resources.read_volumes);
        assert_eq!(cache.stats(), (1, 1));
        assert_eq!(cache.entries.len(), 1);
    }

    #[test]
    fn task_routing_reuses_exact_path_volume_keys() {
        let task = reuse_task(true);
        let mut cache = VolumeKeyCache::default();

        let first = task_resources_cached(&task, &mut cache, None);
        let cached_paths = cache.entries.len();
        let second = task_resources_cached(&task, &mut cache, None);

        assert!(cached_paths >= 2);
        assert_eq!(cache.entries.len(), cached_paths);
        assert_eq!(first.read_volumes, second.read_volumes);
        assert_eq!(first.write_volumes, second.write_volumes);
    }

    #[test]
    fn hardlink_reuse_accounts_for_hashing_and_metadata_capacity() {
        let resources = task_resources(&reuse_task(false));
        assert_eq!(resources.read_volumes.len(), 1);
        assert!(resources.write_volumes.is_empty());
        assert_eq!(resources.metadata_volumes.len(), 1);
        assert!(resources.reuse_commit);
        assert_eq!(resources.priority_cost, 1);
        assert_eq!(resources.service_estimate.cpu_cost, 1);
        assert_eq!(resources.service_estimate.storage_read_bytes, 1);
        assert_eq!(resources.service_estimate.storage_write_bytes, 0);
        assert_eq!(resources.service_estimate.metadata_ops, 1);
        assert_eq!(resources.run, RunClass::Cpu);
    }

    #[test]
    fn copy_reuse_preserves_same_volume_read_and_write_pressure() {
        let resources = task_resources(&reuse_task(true));
        assert_eq!(resources.read_volumes.len(), 1);
        assert_eq!(resources.write_volumes.len(), 1);
        assert_eq!(resources.read_volumes, resources.write_volumes);
        assert!(resources.metadata_volumes.is_empty());
        assert_eq!(resources.storage_reservations.len(), 1);
        assert_eq!(resources.storage_reservations[0].bytes, 1);
        assert!(!resources.reuse_commit);
        assert_eq!(resources.service_estimate.storage_read_bytes, 1);
        assert_eq!(resources.service_estimate.storage_write_bytes, 1);
        assert_eq!(resources.run, RunClass::AsyncIo);
    }

    #[test]
    fn delete_manifest_uses_async_dispatcher_runtime() {
        let resources = task_resources(&Task::ApplyDeleteManifest {
            install_root: PathBuf::from("game"),
        });
        assert_eq!(resources.run, RunClass::AsyncIo);
    }

    #[test]
    fn reuse_hardlink_uses_cpu_dispatcher_runtime() {
        let reuse = task_resources(&reuse_task(false));
        assert_eq!(reuse.run, RunClass::Cpu);
    }

    #[test]
    fn repair_route_waits_for_its_network_lane_before_source_selection() {
        let resources = task_resources(&Task::Download {
            url: "https://example.invalid/file.bin".to_string(),
            dest: PathBuf::from("game/file.bin"),
            logical_path: "file.bin".to_string(),
            expected_hash: "00".repeat(16).into(),
            expected_size: Some(4),
            retry_count: 0,
            transfer_class: TransferClass::General,
            archive_repair: Some(ArchiveRepairSession::new(
                Vec::new(),
                PathBuf::from("game"),
                Arc::new(BTreeMap::new()),
            )),
            resume: Some(DownloadResumeState::new(
                0,
                crate::ContentHash::Md5(String::new()).hasher(),
            )),
        });

        assert_eq!(resources.run, RunClass::AsyncIo);
        assert_eq!(resources.network, Some(NetworkClass::General));
        assert_eq!(resources.priority_cost, 4);
        assert_eq!(resources.service_estimate.network_bytes, 4);
        assert_eq!(resources.service_estimate.storage_write_bytes, 4);
        assert_eq!(resources.storage_reservations.len(), 1);
        assert_eq!(resources.storage_reservations[0].bytes, 4);
    }

    #[test]
    fn archive_range_reserves_only_the_partial_file_suffix() {
        let temp = tempfile::tempdir().unwrap();
        let cache_path = temp.path().join("v0000-0-10.range");
        let part_path = cache_path.with_extension("range.part");
        std::fs::write(&part_path, [0u8; 4]).unwrap();
        let range = ArchiveRangeRequest {
            volume_index: 0,
            local_range: 0..10,
            global_range: 0..10,
            url: "https://example.invalid/archive.zip.001".to_string(),
            cache_path,
        };
        let mut resources = ResourceRequest::default();

        route_archive_range_write(&mut resources, &range, &mut VolumeKeyCache::default());
        normalize_volumes(&mut resources);

        assert_eq!(resources.storage_reservations.len(), 1);
        assert_eq!(resources.storage_reservations[0].bytes, 6);
        assert_eq!(resources.mutation_paths.len(), 2);
    }

    #[test]
    fn resumed_download_reserves_only_the_missing_suffix() {
        let resources = task_resources(&Task::Download {
            url: "https://example.invalid/file.bin".to_string(),
            dest: PathBuf::from("game/file.bin"),
            logical_path: "file.bin".to_string(),
            expected_hash: "00".repeat(16).into(),
            expected_size: Some(10),
            retry_count: 0,
            transfer_class: TransferClass::General,
            archive_repair: None,
            resume: Some(DownloadResumeState::new(
                4,
                crate::ContentHash::Md5(String::new()).hasher(),
            )),
        });

        assert_eq!(resources.storage_reservations.len(), 1);
        assert_eq!(resources.storage_reservations[0].bytes, 6);
    }

    #[test]
    fn simultaneous_reservations_on_one_volume_are_combined() {
        let mut resources = ResourceRequest {
            storage_reservations: vec![
                StorageReservation {
                    volume: "volume-a".to_string(),
                    probe_path: PathBuf::from("a.bin"),
                    bytes: 4,
                },
                StorageReservation {
                    volume: "volume-a".to_string(),
                    probe_path: PathBuf::from("b.bin"),
                    bytes: 6,
                },
            ],
            ..ResourceRequest::default()
        };

        normalize_volumes(&mut resources);

        assert_eq!(resources.storage_reservations.len(), 1);
        assert_eq!(resources.storage_reservations[0].bytes, 10);
    }

    #[test]
    fn patch_prepare_collects_top_level_and_deferred_files_only() {
        let temp = tempfile::tempdir().unwrap();
        let install_root = temp.path().join("install");
        let stage_root = temp.path().join("stage");
        std::fs::create_dir_all(stage_root.join(PATCH_STAGE_DIR)).unwrap();
        std::fs::write(stage_root.join("top.bin"), [0u8; 4]).unwrap();
        std::fs::write(stage_root.join("config.ini"), [0u8; 7]).unwrap();
        std::fs::write(
            stage_root.join(PATCH_STAGE_DIR).join("payload.bin"),
            [0u8; 9],
        )
        .unwrap();
        std::fs::write(stage_root.join(crate::PATCH_MANIFEST_NAME), b"{}").unwrap();

        let plan = PatchPlan {
            schema_version: PatchPlan::SCHEMA_VERSION,
            install_root: install_root.clone(),
            stage_root,
            vfs_base_path: PathBuf::from("Data/VFS"),
            vfs_destination: install_root.join("Data/VFS"),
            work_dir: None,
            entries: Vec::new(),
            delete_paths: Vec::new(),
            deferred_paths: vec![PathBuf::from("config.ini")],
        };
        let files = patch_prepare_commit_files(&plan)
            .into_iter()
            .map(|(_, destination, bytes)| (destination, bytes))
            .collect::<BTreeMap<_, _>>();

        assert_eq!(files.len(), 2);
        assert_eq!(files.get(&install_root.join("top.bin")), Some(&4));
        assert_eq!(
            files.get(
                &griffr_patch_path(&install_root)
                    .join(PATCH_DEFERRED_DIR)
                    .join("config.ini")
            ),
            Some(&7)
        );
    }

    #[test]
    fn extracted_vfs_root_routes_only_plan_loading() {
        let install_root = PathBuf::from("install");
        let resources = task_resources(&Task::ApplyExtractedVfsPatchManifest { install_root });
        assert_eq!(resources.run, RunClass::Cpu);
        assert!(resources.storage_reservations.is_empty());
        assert!(resources.write_volumes.is_empty());
        assert_eq!(resources.read_volumes.len(), 1);
    }
}
