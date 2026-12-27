use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::task_pool::fs_ops::storage_volume_group_key;
use crate::{DELETE_FILES_MANIFEST_NAME, PATCH_MANIFEST_NAME, PATCH_STAGE_DIR};

use super::{entry_wave_indices, PatchPlan, PlannedPatchSource};

fn is_patch_archive_control_path(path: &Path) -> bool {
    path == Path::new(PATCH_MANIFEST_NAME)
        || path == Path::new(DELETE_FILES_MANIFEST_NAME)
        || path.starts_with(PATCH_STAGE_DIR)
}

fn reclaimable_bytes(path: &Path) -> u64 {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return 0;
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            FileStandardInfo, GetFileInformationByHandleEx, FILE_STANDARD_INFO,
        };
        if metadata.file_attributes() & 0x400 != 0 {
            return 0;
        }
        let Ok(file) = std::fs::File::open(path) else {
            return 0;
        };
        let mut info = std::mem::MaybeUninit::<FILE_STANDARD_INFO>::uninit();
        // The file stays open for the query; only success initializes info.
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStandardInfo,
                info.as_mut_ptr().cast(),
                std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
            )
        } == 0
        {
            return 0;
        }
        let info = unsafe { info.assume_init() };
        if info.NumberOfLinks != 1 {
            return 0;
        }
        metadata.len().min(info.AllocationSize.max(0) as u64)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return 0;
        }
        // Filesystem snapshots/reflinks can retain even these blocks.
        metadata.len().min(metadata.blocks().saturating_mul(512))
    }
    #[cfg(not(any(windows, unix)))]
    0
}

fn replacement_space_delta(existing: u64, output: u64) -> (u64, u64) {
    (
        output.saturating_sub(existing),
        existing.saturating_sub(output),
    )
}

#[derive(Debug, Default)]
struct VolumeSpaceLedger {
    current: BTreeMap<String, i128>,
    peak: BTreeMap<String, u64>,
}

impl VolumeSpaceLedger {
    fn adjust(&mut self, volume: &str, delta: i128) {
        if delta == 0 {
            return;
        }
        let current = self.current.entry(volume.to_string()).or_default();
        *current += delta;
        let positive = (*current).max(0) as u64;
        let peak = self.peak.entry(volume.to_string()).or_default();
        *peak = (*peak).max(positive);
    }

    fn add(&mut self, volume: &str, bytes: u64) {
        self.adjust(volume, i128::from(bytes));
    }

    fn remove(&mut self, volume: &str, bytes: u64) {
        self.adjust(volume, -i128::from(bytes));
    }

    fn peak(&self, volume: &str) -> u64 {
        self.peak.get(volume).copied().unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SimulatedSpacePeaks {
    pub(super) install: u64,
    pub(super) vfs: u64,
    pub(super) work: u64,
}

fn logical_vfs_root(plan: &PatchPlan) -> PathBuf {
    plan.install_root.join(&plan.vfs_base_path)
}

fn physical_delete_path(plan: &PatchPlan, relative: &Path) -> PathBuf {
    if plan.vfs_destination != logical_vfs_root(plan) {
        if let Ok(vfs_relative) = relative.strip_prefix(&plan.vfs_base_path) {
            return plan.vfs_destination.join(vfs_relative);
        }
    }
    plan.install_root.join(relative)
}

fn logical_path_for_physical(plan: &PatchPlan, path: &Path) -> PathBuf {
    if let Ok(vfs_relative) = path.strip_prefix(&plan.vfs_destination) {
        return logical_vfs_root(plan).join(vfs_relative);
    }
    path.to_path_buf()
}

pub(super) fn simulate_space_peaks(
    plan: &PatchPlan,
    archive_entries: &BTreeMap<String, u64>,
    planned_extract_bytes: u64,
    relocating_vfs_bytes: u64,
    direct_expected_files: Option<&BTreeMap<String, griffr_hypergryph_api::GameFileEntry>>,
) -> Result<SimulatedSpacePeaks> {
    let install_key = storage_volume_group_key(&plan.install_root);
    let stage_key = storage_volume_group_key(&plan.stage_root);
    let vfs_key = storage_volume_group_key(&plan.vfs_destination);
    let work_key = plan.work_dir.as_deref().map(storage_volume_group_key);
    let mut ledger = VolumeSpaceLedger::default();

    // Direct archive entries are never allocated on the staging volume.
    // Treat all other selected entries as one conservative staging wave.
    let direct_root = direct_expected_files.map(|_| plan.install_root.as_path());
    let mut direct_archive = BTreeMap::new();
    for (name, size) in archive_entries {
        let relative = Path::new(name);
        if is_patch_archive_control_path(relative)
            || plan.deferred_paths.contains(&relative.to_path_buf())
        {
            continue;
        }
        if let Some(destination) = crate::task_pool::fs_ops::path_safety::archive_direct_destination(
            direct_root,
            name,
            direct_expected_files.and_then(|files| files.get(&name.to_ascii_lowercase())),
        ) {
            direct_archive.insert(name, (destination, *size));
        }
    }
    let direct_bytes = direct_archive.values().map(|(_, size)| *size).sum::<u64>();
    ledger.add(
        &stage_key,
        planned_extract_bytes.saturating_sub(direct_bytes),
    );
    // Any order of independent direct writes is possible. Count all positive
    // net allocations before crediting shrinking outputs.
    let mut direct_shrink = 0u64;
    for (destination, size) in direct_archive.values() {
        let old = reclaimable_bytes(destination);
        let (growth, shrink) = replacement_space_delta(old, *size);
        ledger.add(&install_key, growth);
        direct_shrink = direct_shrink.saturating_add(shrink);
    }
    ledger.remove(&install_key, direct_shrink);

    // First-time external asset setup copies each file before deleting its source.
    // A move on the same volume only renames the file and needs no more blocks.
    if relocating_vfs_bytes > 0 && install_key != vfs_key {
        ledger.add(&vfs_key, relocating_vfs_bytes);
        // Logical relocation length does not prove that those source blocks
        // will be freed (e.g. hard links).
    }

    let top_level = archive_entries
        .iter()
        .filter_map(|(name, size)| {
            let relative = PathBuf::from(name);
            (!is_patch_archive_control_path(&relative) && !direct_archive.contains_key(name))
                .then_some((relative, *size))
        })
        .collect::<Vec<_>>();

    // Later patch/delete phases must not credit the same old allocation a
    // second time if a top-level archive entry has already replaced it.
    let replaced_archive_paths = direct_archive
        .values()
        .map(|(path, _)| crate::artifact::physical_path_key(path))
        .chain(
            top_level
                .iter()
                .map(|(path, _)| crate::artifact::physical_path_key(&plan.install_root.join(path))),
        )
        .collect::<BTreeSet<_>>();
    let original_reclaimable = |path: &Path| {
        if replaced_archive_paths.contains(&crate::artifact::physical_path_key(path)) {
            0
        } else {
            reclaimable_bytes(path)
        }
    };

    // Cross-volume commit workers may have destination temp copies in flight
    // while all sources still exist. Treat the full commit set as one wave;
    // this is conservative for any configured commit slot count.
    if stage_key != install_key {
        ledger.add(&install_key, top_level.iter().map(|(_, size)| *size).sum());
    }
    for (relative, size) in &top_level {
        if stage_key != install_key {
            ledger.remove(&stage_key, *size);
        }
        if !plan.deferred_paths.contains(relative) {
            ledger.remove(
                &install_key,
                reclaimable_bytes(&plan.install_root.join(relative)),
            );
        }
    }

    let outputs = plan
        .entries
        .iter()
        .map(|entry| plan.vfs_base_path.join(&entry.name))
        .collect::<BTreeSet<_>>();
    let bases = plan
        .entries
        .iter()
        .filter_map(|entry| match &entry.source {
            PlannedPatchSource::Hdiff { base, .. } => Some(base.clone()),
            PlannedPatchSource::AlreadyPresent | PlannedPatchSource::Local { .. } => None,
        })
        .collect::<BTreeSet<_>>();

    // The runner removes delete-only paths before patching, making that space
    // available to later waves. Signed deltas preserve this reclaimed capacity.
    let protected_paths = bases
        .iter()
        .chain(plan.entries.iter().map(|entry| &entry.destination))
        .map(|path| PathBuf::from(crate::artifact::physical_path_key(path)))
        .collect::<BTreeSet<_>>();
    let mut credited_deletes = BTreeSet::new();
    for relative in &plan.delete_paths {
        let physical = physical_delete_path(plan, relative);
        let key = PathBuf::from(crate::artifact::physical_path_key(&physical));
        if !protected_paths
            .range(key.clone()..)
            .next()
            .is_some_and(|path| path.starts_with(&key))
            && credited_deletes.insert(key)
        {
            let existing = original_reclaimable(&plan.install_root.join(relative));
            ledger.remove(&storage_volume_group_key(&physical), existing);
        }
    }

    let mut current_sizes = BTreeMap::<String, u64>::new();
    for entry in &plan.entries {
        current_sizes
            .entry(crate::artifact::physical_path_key(&entry.destination))
            .or_insert_with(|| {
                original_reclaimable(&logical_path_for_physical(plan, &entry.destination))
            });
        if let PlannedPatchSource::Hdiff { base, .. } = &entry.source {
            current_sizes
                .entry(crate::artifact::physical_path_key(base))
                .or_insert_with(|| original_reclaimable(&logical_path_for_physical(plan, base)));
        }
    }
    let delete_set = plan.delete_paths.iter().cloned().collect::<BTreeSet<_>>();
    let mut remaining_consumers = BTreeMap::<String, usize>::new();
    for entry in &plan.entries {
        if let PlannedPatchSource::Hdiff { base, .. } = &entry.source {
            *remaining_consumers
                .entry(crate::artifact::physical_path_key(base))
                .or_default() += 1;
        }
    }

    for wave in entry_wave_indices(plan)? {
        reserve_wave_outputs(
            plan,
            &wave,
            &vfs_key,
            work_key.as_deref(),
            direct_root,
            &mut current_sizes,
            &mut ledger,
        );
        commit_wave_outputs(
            plan,
            wave,
            &vfs_key,
            &outputs,
            &delete_set,
            &mut current_sizes,
            &mut remaining_consumers,
            &mut ledger,
        );
    }

    Ok(SimulatedSpacePeaks {
        install: ledger.peak(&install_key),
        vfs: ledger.peak(&vfs_key),
        work: work_key.as_deref().map(|key| ledger.peak(key)).unwrap_or(0),
    })
}

fn reserve_wave_outputs(
    plan: &PatchPlan,
    wave: &[usize],
    vfs_key: &str,
    work_key: Option<&str>,
    direct_root: Option<&Path>,
    current_sizes: &mut BTreeMap<String, u64>,
    ledger: &mut VolumeSpaceLedger,
) {
    // Independent HDiff writers unlink their own destination before allocating.
    // Count only their positive net growth until the whole wave completes.
    // Local payloads may use a hardlink or a copy fallback; keep the full
    // allocation bound because scheduler admission precedes that attempt.
    let mut direct_shrink = 0u64;
    for index in wave {
        let entry = &plan.entries[*index];
        match &entry.source {
            PlannedPatchSource::AlreadyPresent => {}
            PlannedPatchSource::Local { .. } => {
                // A same-volume hard link normally costs no file data. Model
                // the copy fallback and retain all staged payloads until cleanup.
                ledger.add(vfs_key, entry.expected_size);
            }
            PlannedPatchSource::Hdiff { .. } => {
                if crate::task_pool::fs_ops::path_safety::patch_direct_destination(
                    plan,
                    entry,
                    direct_root,
                )
                .is_some()
                {
                    let old = current_sizes
                        .insert(crate::artifact::physical_path_key(&entry.destination), 0)
                        .unwrap_or(0);
                    let (growth, shrink) = replacement_space_delta(old, entry.expected_size);
                    ledger.add(vfs_key, growth);
                    direct_shrink = direct_shrink.saturating_add(shrink);
                } else {
                    ledger.add(work_key.unwrap_or(vfs_key), entry.expected_size);
                }
            }
        }
    }

    ledger.remove(vfs_key, direct_shrink);

    // External work output is copied to a destination-local temp while the
    // HDiff temp still exists, so both allocations overlap.
    if let Some(work_key) = work_key {
        for index in wave {
            let entry = &plan.entries[*index];
            if matches!(&entry.source, PlannedPatchSource::Hdiff { .. }) {
                ledger.add(vfs_key, entry.expected_size);
            }
        }
        for index in wave {
            let entry = &plan.entries[*index];
            if matches!(&entry.source, PlannedPatchSource::Hdiff { .. }) {
                ledger.remove(work_key, entry.expected_size);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn commit_wave_outputs(
    plan: &PatchPlan,
    wave: Vec<usize>,
    vfs_key: &str,
    outputs: &BTreeSet<PathBuf>,
    delete_set: &BTreeSet<PathBuf>,
    current_sizes: &mut BTreeMap<String, u64>,
    remaining_consumers: &mut BTreeMap<String, usize>,
    ledger: &mut VolumeSpaceLedger,
) {
    for index in wave {
        let entry = &plan.entries[index];
        let key = crate::artifact::physical_path_key(&entry.destination);
        let existing = current_sizes.get(&key).copied().unwrap_or(0);
        match &entry.source {
            PlannedPatchSource::AlreadyPresent => {}
            PlannedPatchSource::Local { .. } => {
                ledger.remove(vfs_key, existing);
                // The destination can share the staged source inode.
                current_sizes.insert(crate::artifact::physical_path_key(&entry.destination), 0);
            }
            PlannedPatchSource::Hdiff { base, .. } => {
                ledger.remove(vfs_key, existing);
                current_sizes.insert(key, entry.expected_size);
                release_last_deleted_base(
                    plan,
                    base,
                    outputs,
                    delete_set,
                    current_sizes,
                    remaining_consumers,
                    ledger,
                );
            }
        }
    }
}

fn release_last_deleted_base(
    plan: &PatchPlan,
    base: &Path,
    outputs: &BTreeSet<PathBuf>,
    delete_set: &BTreeSet<PathBuf>,
    current_sizes: &mut BTreeMap<String, u64>,
    remaining_consumers: &mut BTreeMap<String, usize>,
    ledger: &mut VolumeSpaceLedger,
) {
    let key = crate::artifact::physical_path_key(base);
    let Some(remaining) = remaining_consumers.get_mut(&key) else {
        return;
    };
    *remaining = remaining.saturating_sub(1);
    if *remaining != 0 {
        return;
    }
    let relative = if let Ok(vfs_relative) = base.strip_prefix(&plan.vfs_destination) {
        Some(plan.vfs_base_path.join(vfs_relative))
    } else {
        base.strip_prefix(&plan.install_root)
            .ok()
            .map(Path::to_path_buf)
    };
    if !relative
        .as_ref()
        .is_some_and(|relative| delete_set.contains(relative) && !outputs.contains(relative))
    {
        return;
    }
    let base_size = current_sizes.get(&key).copied().unwrap_or(0);
    ledger.remove(&storage_volume_group_key(base), base_size);
    current_sizes.insert(key, 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlannedPatchEntry;

    fn hdiff_entry(
        root: &Path,
        name: &str,
        base: &str,
        payload: &str,
        size: u64,
    ) -> PlannedPatchEntry {
        PlannedPatchEntry {
            name: name.to_string(),
            destination: root.join("VFS").join(name),
            expected_md5: "output".to_string(),
            expected_size: size,
            source: PlannedPatchSource::Hdiff {
                base: root.join("VFS").join(base),
                payload: PathBuf::from(payload),
                base_md5: "base".to_string(),
                base_size: 1,
            },
        }
    }

    fn plan(root: &Path, entries: Vec<PlannedPatchEntry>) -> PatchPlan {
        PatchPlan {
            schema_version: PatchPlan::SCHEMA_VERSION,
            install_root: root.to_path_buf(),
            stage_root: root.join("stage"),
            vfs_base_path: PathBuf::from("VFS"),
            vfs_destination: root.join("VFS"),
            work_dir: None,
            entries,
            delete_paths: Vec::new(),
            deferred_paths: Vec::new(),
        }
    }

    #[test]
    fn dependency_wave_peak_sums_parallel_outputs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("install");
        std::fs::create_dir_all(root.join("VFS")).unwrap();
        std::fs::write(root.join("VFS/base-a"), b"a").unwrap();
        std::fs::write(root.join("VFS/base-b"), b"b").unwrap();
        let entries = vec![
            hdiff_entry(&root, "a", "base-a", "patch/a", 40),
            hdiff_entry(&root, "b", "base-b", "patch/b", 60),
        ];
        let plan = plan(&root, entries);
        let archive = BTreeMap::from([("patch/a".to_string(), 5), ("patch/b".to_string(), 5)]);

        let peaks = simulate_space_peaks(&plan, &archive, 10, 0, None).unwrap();

        assert_eq!(peaks.install, 110);
    }

    #[test]
    fn delete_only_space_is_reused_by_later_wave() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("install");
        std::fs::create_dir_all(root.join("VFS")).unwrap();
        std::fs::write(root.join("VFS/base"), b"a").unwrap();
        std::fs::write(root.join("obsolete.bin"), vec![0u8; 80]).unwrap();
        let mut plan = plan(
            &root,
            vec![hdiff_entry(&root, "output", "base", "patch/output", 50)],
        );
        plan.delete_paths.push(PathBuf::from("obsolete.bin"));
        let archive = BTreeMap::from([("patch/output".to_string(), 10)]);

        let peaks = simulate_space_peaks(&plan, &archive, 100, 0, None).unwrap();

        assert_eq!(peaks.install, 100);
    }

    #[test]
    fn direct_hdiff_peak_reclaims_only_unshared_destination() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("install");
        std::fs::create_dir_all(root.join("VFS")).unwrap();
        let size = 1024 * 1024u64;
        let base = root.join("VFS/base");
        let output = root.join("VFS/output");
        std::fs::write(&base, b"base").unwrap();
        std::fs::write(&output, vec![7; size as usize]).unwrap();
        let entries = vec![hdiff_entry(
            &root,
            "output",
            "base",
            "vfs_files/vfs_patch/output",
            size,
        )];
        let plan = plan(&root, entries);
        let archive = BTreeMap::from([("vfs_files/vfs_patch/output".to_string(), 4096)]);
        let expected = BTreeMap::new();
        let staged = simulate_space_peaks(&plan, &archive, 4096, 0, None).unwrap();
        let direct = simulate_space_peaks(&plan, &archive, 4096, 0, Some(&expected)).unwrap();
        assert_eq!(staged.install, size + 4096);
        let reclaimed = reclaimable_bytes(&output);
        assert_eq!(direct.install, size + 4096 - reclaimed);

        std::fs::hard_link(&output, temp.path().join("shared")).unwrap();
        assert_eq!(reclaimable_bytes(&output), 0);
        let shared = simulate_space_peaks(&plan, &archive, 4096, 0, Some(&expected)).unwrap();
        assert_eq!(shared.install, staged.install);
        let mut self_patch = plan;
        if let PlannedPatchSource::Hdiff { base, .. } = &mut self_patch.entries[0].source {
            *base = output;
        }
        let self_peak =
            simulate_space_peaks(&self_patch, &archive, 4096, 0, Some(&expected)).unwrap();
        assert_eq!(self_peak.install, staged.install);
        eprintln!(
            "HDiff peak estimate: staged={} direct={} shared={} self={}",
            staged.install, direct.install, shared.install, self_peak.install
        );
    }

    #[test]
    fn archive_capacity_excludes_direct_output_from_staging() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("install");
        std::fs::create_dir_all(&root).unwrap();
        let size = 1024 * 1024u64;
        let output = root.join("payload.bin");
        std::fs::write(&output, vec![3; size as usize]).unwrap();
        let plan = plan(&root, Vec::new());
        let archive = BTreeMap::from([("payload.bin".to_string(), size)]);
        let expected = BTreeMap::from([(
            "payload.bin".to_string(),
            griffr_hypergryph_api::GameFileEntry {
                path: "payload.bin".into(),
                md5: "00".repeat(16),
                size,
            },
        )]);
        let staged = simulate_space_peaks(&plan, &archive, size, 0, None).unwrap();
        let direct = simulate_space_peaks(&plan, &archive, size, 0, Some(&expected)).unwrap();
        assert_eq!(staged.install, size);
        assert_eq!(direct.install, size - reclaimable_bytes(&output));
        std::fs::hard_link(&output, temp.path().join("peer")).unwrap();
        let shared = simulate_space_peaks(&plan, &archive, size, 0, Some(&expected)).unwrap();
        assert_eq!(shared.install, size);
        eprintln!(
            "Archive peak estimate: staged={} direct={} shared={}",
            staged.install, direct.install, shared.install
        );
    }
}
