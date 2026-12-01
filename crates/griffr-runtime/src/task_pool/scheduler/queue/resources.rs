use std::collections::{BTreeMap, BTreeSet};

use rapidhash::{RapidHashMap as HashMap, RapidHashSet as HashSet};

use super::super::routing::{ResourceRequest, RunClass};
use crate::task_pool::{
    AdmissionBlockReason, ResourceOccupancy, TaskPoolConfig, VolumeResourceOccupancy,
    VolumeStreamingMode,
};

#[derive(Debug, Default)]
pub(crate) struct AdmissionSnapshot {
    pub(crate) reserved_write_volumes: HashSet<String>,
    pub(crate) storage_available_bytes: HashMap<String, Option<u64>>,
    pub(crate) queued_reuse_commits: usize,
}

#[derive(Debug, Default)]
pub(crate) struct ResourceState {
    pub(crate) network_in_use: usize,
    pub(crate) cpu_in_use: usize,
    pub(crate) blocking_in_use: usize,
    pub(crate) extract_in_use: usize,
    pub(crate) volume_reads: HashMap<String, usize>,
    pub(crate) volume_writes: HashMap<String, usize>,
    pub(crate) volume_metadata: HashMap<String, usize>,
    pub(crate) archive_savers: HashMap<String, usize>,
    pub(crate) archive_commits: HashMap<String, usize>,
    pub(crate) storage_reserved_bytes: HashMap<String, u64>,
    pub(crate) mutation_paths: HashSet<String>,
    pub(crate) reuse_commits_in_use: usize,
}

impl ResourceState {
    pub(crate) fn occupancy(&self, config: &TaskPoolConfig) -> ResourceOccupancy {
        let mut volume_keys = BTreeSet::new();
        volume_keys.extend(self.volume_reads.keys().cloned());
        volume_keys.extend(self.volume_writes.keys().cloned());
        volume_keys.extend(self.volume_metadata.keys().cloned());
        volume_keys.extend(self.storage_reserved_bytes.keys().cloned());

        let volumes = volume_keys
            .into_iter()
            .map(|volume| {
                let policy = config.volume_policy(&volume);
                let reads_used = self.volume_reads.get(&volume).copied().unwrap_or(0);
                let writes_used = self.volume_writes.get(&volume).copied().unwrap_or(0);
                let metadata_used = self.volume_metadata.get(&volume).copied().unwrap_or(0);
                let streaming_pressure_used = match policy.streaming_mode {
                    VolumeStreamingMode::Exclusive => reads_used.max(writes_used),
                    VolumeStreamingMode::Mixed => reads_used.saturating_add(writes_used),
                };
                VolumeResourceOccupancy {
                    volume,
                    reads_used,
                    reads_cap: policy.read_limit,
                    writes_used,
                    writes_cap: policy.write_limit,
                    metadata_used,
                    metadata_cap: policy.metadata_limit,
                    streaming_pressure_used,
                    streaming_pressure_cap: policy.streaming_pressure_limit,
                }
            })
            .collect();

        ResourceOccupancy {
            cpu_used: self.cpu_in_use,
            cpu_cap: config.cpu_slots,
            network_used: self.network_in_use,
            network_cap: config.network_slots,
            blocking_used: self.blocking_in_use,
            blocking_cap: config.blocking_slots,
            extract_used: self.extract_in_use,
            extract_cap: config.extract_slots,
            reuse_commits_used: self.reuse_commits_in_use,
            mutation_paths_used: self.mutation_paths.len(),
            storage_reserved_bytes: self
                .storage_reserved_bytes
                .iter()
                .map(|(volume, bytes)| (volume.clone(), *bytes))
                .collect::<BTreeMap<_, _>>(),
            volumes,
        }
    }

    pub(crate) fn can_acquire(
        &self,
        request: &ResourceRequest,
        config: &TaskPoolConfig,
        admission: &AdmissionSnapshot,
    ) -> bool {
        if (request.uses_cpu() && self.cpu_in_use >= config.cpu_slots)
            || (request.run == RunClass::Blocking && self.blocking_in_use >= config.blocking_slots)
        {
            return false;
        }
        if request.network.is_some() && self.network_in_use >= config.network_slots {
            return false;
        }
        if request.extract && self.extract_in_use >= config.extract_slots {
            return false;
        }
        if request.reuse_probe
            && self
                .reuse_commits_in_use
                .saturating_add(admission.queued_reuse_commits)
                >= config.reuse_queue_limit.max(1)
        {
            return false;
        }
        if request
            .archive_save_volumes
            .iter()
            .any(|volume| self.archive_savers.get(volume).copied().unwrap_or(0) > 0)
        {
            return false;
        }
        if request
            .archive_commit_volumes
            .iter()
            .any(|(volume, cross_volume)| {
                let limit = if *cross_volume { 3 } else { 1 };
                self.archive_commits.get(volume).copied().unwrap_or(0) >= limit
            })
        {
            return false;
        }
        if self.has_mutation_conflict(&request.mutation_paths) {
            return false;
        }
        if !self.can_reserve_storage(request, admission) {
            return false;
        }

        for volume in &request.read_volumes {
            if !self.can_acquire_volume(request, config, admission, volume) {
                return false;
            }
        }
        for volume in &request.write_volumes {
            if request.read_volumes.contains(volume) {
                continue;
            }
            if !self.can_acquire_volume(request, config, admission, volume) {
                return false;
            }
        }
        for volume in &request.metadata_volumes {
            if request.read_volumes.contains(volume) || request.write_volumes.contains(volume) {
                continue;
            }
            if !self.can_acquire_volume(request, config, admission, volume) {
                return false;
            }
        }
        true
    }

    /// Return every resource constraint that currently blocks `request`.
    ///
    /// This is deliberately separate from `can_acquire`: the production fast
    /// path stays boolean/allocation-free, while measurement builds can pay for
    /// richer diagnostics only when tracing is enabled.
    pub(crate) fn explain_block(
        &self,
        request: &ResourceRequest,
        config: &TaskPoolConfig,
        admission: &AdmissionSnapshot,
    ) -> Vec<AdmissionBlockReason> {
        let mut reasons = Vec::new();

        if request.uses_cpu() && self.cpu_in_use >= config.cpu_slots {
            reasons.push(AdmissionBlockReason::Cpu);
        }
        if request.run == RunClass::Blocking && self.blocking_in_use >= config.blocking_slots {
            reasons.push(AdmissionBlockReason::Blocking);
        }
        if request.network.is_some() && self.network_in_use >= config.network_slots {
            reasons.push(AdmissionBlockReason::Network);
        }
        if request.extract && self.extract_in_use >= config.extract_slots {
            reasons.push(AdmissionBlockReason::Extract);
        }
        if request.reuse_probe
            && self
                .reuse_commits_in_use
                .saturating_add(admission.queued_reuse_commits)
                >= config.reuse_queue_limit.max(1)
        {
            reasons.push(AdmissionBlockReason::ReuseQueue);
        }
        for volume in &request.archive_save_volumes {
            if self.archive_savers.get(volume).copied().unwrap_or(0) > 0 {
                reasons.push(AdmissionBlockReason::ArchiveSave(volume.clone()));
            }
        }
        for (volume, cross_volume) in &request.archive_commit_volumes {
            let limit = if *cross_volume { 3 } else { 1 };
            if self.archive_commits.get(volume).copied().unwrap_or(0) >= limit {
                reasons.push(AdmissionBlockReason::ArchiveCommit(volume.clone()));
            }
        }
        if self.has_mutation_conflict(&request.mutation_paths) {
            reasons.push(AdmissionBlockReason::MutationConflict);
        }
        for reservation in &request.storage_reservations {
            let active = self
                .storage_reserved_bytes
                .get(&reservation.volume)
                .copied()
                .unwrap_or(0);
            if active == 0 {
                continue;
            }
            let Some(available) = admission
                .storage_available_bytes
                .get(&reservation.volume)
                .copied()
                .flatten()
            else {
                continue;
            };
            if !storage_reservation_fits(active, reservation.bytes, available) {
                reasons.push(AdmissionBlockReason::StorageReservation(
                    reservation.volume.clone(),
                ));
            }
        }

        let mut explained_volumes = HashSet::default();
        for volume in request
            .read_volumes
            .iter()
            .chain(&request.write_volumes)
            .chain(&request.metadata_volumes)
        {
            if explained_volumes.insert(volume.clone()) {
                self.explain_volume_block(request, config, admission, volume, &mut reasons);
            }
        }

        reasons
    }

    fn explain_volume_block(
        &self,
        request: &ResourceRequest,
        config: &TaskPoolConfig,
        admission: &AdmissionSnapshot,
        volume: &str,
        reasons: &mut Vec<AdmissionBlockReason>,
    ) {
        let policy = config.volume_policy(volume);
        let wants_read = request
            .read_volumes
            .iter()
            .any(|item| item.as_str() == volume);
        let wants_write = request
            .write_volumes
            .iter()
            .any(|item| item.as_str() == volume);
        let wants_metadata = request
            .metadata_volumes
            .iter()
            .any(|item| item.as_str() == volume);
        let reads = self.volume_reads.get(volume).copied().unwrap_or(0);
        let writes = self.volume_writes.get(volume).copied().unwrap_or(0);
        let metadata = self.volume_metadata.get(volume).copied().unwrap_or(0);

        if reads.saturating_add(usize::from(wants_read)) > policy.read_limit {
            reasons.push(AdmissionBlockReason::VolumeRead(volume.to_owned()));
        }
        if writes.saturating_add(usize::from(wants_write)) > policy.write_limit {
            reasons.push(AdmissionBlockReason::VolumeWrite(volume.to_owned()));
        }
        if metadata.saturating_add(usize::from(wants_metadata)) > policy.metadata_limit {
            reasons.push(AdmissionBlockReason::Metadata(volume.to_owned()));
        }

        let (current_pressure, requested_pressure, exclusive_conflict) = match policy.streaming_mode
        {
            VolumeStreamingMode::Exclusive => {
                let conflict = (wants_read && writes > 0)
                    || (wants_write && reads > 0)
                    || (wants_metadata && (reads > 0 || writes > 0))
                    || ((wants_read || wants_write) && metadata > 0);
                (
                    reads.max(writes),
                    usize::from(wants_read || wants_write),
                    conflict,
                )
            }
            VolumeStreamingMode::Mixed => (
                reads.saturating_add(writes),
                usize::from(wants_read).saturating_add(usize::from(wants_write)),
                false,
            ),
        };
        if exclusive_conflict {
            reasons.push(AdmissionBlockReason::VolumeStreaming(volume.to_owned()));
        }

        if matches!(policy.streaming_mode, VolumeStreamingMode::Exclusive)
            && admission.reserved_write_volumes.contains(volume)
            && !wants_write
            && wants_metadata
        {
            reasons.push(AdmissionBlockReason::WriterReservation(volume.to_owned()));
        }

        let reserve_for_waiting_writer = usize::from(
            admission.reserved_write_volumes.contains(volume)
                && requested_pressure > 0
                && !wants_write
                && writes < policy.write_limit,
        );
        if current_pressure
            .saturating_add(requested_pressure)
            .saturating_add(reserve_for_waiting_writer)
            > policy.streaming_pressure_limit
        {
            if reserve_for_waiting_writer > 0
                && current_pressure.saturating_add(requested_pressure)
                    <= policy.streaming_pressure_limit
            {
                reasons.push(AdmissionBlockReason::WriterReservation(volume.to_owned()));
            } else {
                reasons.push(AdmissionBlockReason::VolumeStreaming(volume.to_owned()));
            }
        }
    }

    fn can_acquire_volume(
        &self,
        request: &ResourceRequest,
        config: &TaskPoolConfig,
        admission: &AdmissionSnapshot,
        volume: &str,
    ) -> bool {
        let policy = config.volume_policy(volume);
        let wants_read = request
            .read_volumes
            .iter()
            .any(|item| item.as_str() == volume);
        let wants_write = request
            .write_volumes
            .iter()
            .any(|item| item.as_str() == volume);
        let wants_metadata = request
            .metadata_volumes
            .iter()
            .any(|item| item.as_str() == volume);
        let reads = self.volume_reads.get(volume).copied().unwrap_or(0);
        let writes = self.volume_writes.get(volume).copied().unwrap_or(0);
        let metadata = self.volume_metadata.get(volume).copied().unwrap_or(0);

        if reads.saturating_add(usize::from(wants_read)) > policy.read_limit
            || writes.saturating_add(usize::from(wants_write)) > policy.write_limit
            || metadata.saturating_add(usize::from(wants_metadata)) > policy.metadata_limit
        {
            return false;
        }

        let (current_pressure, requested_pressure) = match policy.streaming_mode {
            VolumeStreamingMode::Exclusive => {
                if (wants_read && writes > 0)
                    || (wants_write && reads > 0)
                    || (wants_metadata && (reads > 0 || writes > 0))
                    || ((wants_read || wants_write) && metadata > 0)
                {
                    return false;
                }
                if admission.reserved_write_volumes.contains(volume)
                    && !wants_write
                    && wants_metadata
                {
                    return false;
                }
                (reads.max(writes), usize::from(wants_read || wants_write))
            }
            VolumeStreamingMode::Mixed => (
                reads.saturating_add(writes),
                usize::from(wants_read).saturating_add(usize::from(wants_write)),
            ),
        };

        let reserve_for_waiting_writer = usize::from(
            admission.reserved_write_volumes.contains(volume)
                && requested_pressure > 0
                && !wants_write
                && writes < policy.write_limit,
        );
        current_pressure
            .saturating_add(requested_pressure)
            .saturating_add(reserve_for_waiting_writer)
            <= policy.streaming_pressure_limit
    }

    fn can_reserve_storage(
        &self,
        request: &ResourceRequest,
        admission: &AdmissionSnapshot,
    ) -> bool {
        request.storage_reservations.iter().all(|reservation| {
            let active = self
                .storage_reserved_bytes
                .get(&reservation.volume)
                .copied()
                .unwrap_or(0);
            if active == 0 {
                return true;
            }
            let Some(available) = admission
                .storage_available_bytes
                .get(&reservation.volume)
                .copied()
                .flatten()
            else {
                return true;
            };
            storage_reservation_fits(active, reservation.bytes, available)
        })
    }

    pub(crate) fn has_mutation_conflict(&self, requested: &[String]) -> bool {
        requested.iter().any(|requested| {
            self.mutation_paths
                .iter()
                .any(|active| mutation_paths_conflict(requested, active))
        })
    }

    pub(crate) fn acquire(&mut self, request: &ResourceRequest) {
        if request.uses_cpu() {
            self.cpu_in_use = self.cpu_in_use.saturating_add(1);
        }
        if request.run == RunClass::Blocking {
            self.blocking_in_use = self.blocking_in_use.saturating_add(1);
        }
        if request.network.is_some() {
            self.network_in_use = self.network_in_use.saturating_add(1);
        }
        if request.extract {
            self.extract_in_use = self.extract_in_use.saturating_add(1);
        }
        for volume in &request.read_volumes {
            *self.volume_reads.entry(volume.clone()).or_default() += 1;
        }
        for volume in &request.write_volumes {
            *self.volume_writes.entry(volume.clone()).or_default() += 1;
        }
        for volume in &request.metadata_volumes {
            *self.volume_metadata.entry(volume.clone()).or_default() += 1;
        }
        for volume in &request.archive_save_volumes {
            *self.archive_savers.entry(volume.clone()).or_default() += 1;
        }
        for (volume, _) in &request.archive_commit_volumes {
            *self.archive_commits.entry(volume.clone()).or_default() += 1;
        }
        for reservation in &request.storage_reservations {
            let reserved = self
                .storage_reserved_bytes
                .entry(reservation.volume.clone())
                .or_default();
            *reserved = reserved.saturating_add(reservation.bytes);
        }
        self.mutation_paths
            .extend(request.mutation_paths.iter().cloned());
        if request.reuse_commit {
            self.reuse_commits_in_use = self.reuse_commits_in_use.saturating_add(1);
        }
    }

    pub(crate) fn release(&mut self, request: &ResourceRequest) {
        if request.uses_cpu() {
            self.cpu_in_use = self.cpu_in_use.saturating_sub(1);
        }
        if request.run == RunClass::Blocking {
            self.blocking_in_use = self.blocking_in_use.saturating_sub(1);
        }
        if request.network.is_some() {
            self.network_in_use = self.network_in_use.saturating_sub(1);
        }
        if request.extract {
            self.extract_in_use = self.extract_in_use.saturating_sub(1);
        }
        for volume in &request.read_volumes {
            decrement(&mut self.volume_reads, volume);
        }
        for volume in &request.write_volumes {
            decrement(&mut self.volume_writes, volume);
        }
        for volume in &request.metadata_volumes {
            decrement(&mut self.volume_metadata, volume);
        }
        for volume in &request.archive_save_volumes {
            decrement(&mut self.archive_savers, volume);
        }
        for (volume, _) in &request.archive_commit_volumes {
            decrement(&mut self.archive_commits, volume);
        }
        for reservation in &request.storage_reservations {
            decrement_bytes(
                &mut self.storage_reserved_bytes,
                &reservation.volume,
                reservation.bytes,
            );
        }
        for path in &request.mutation_paths {
            self.mutation_paths.remove(path);
        }
        if request.reuse_commit {
            self.reuse_commits_in_use = self.reuse_commits_in_use.saturating_sub(1);
        }
    }
}

fn storage_reservation_fits(active: u64, requested: u64, available: u64) -> bool {
    // A single writer is never rejected by an install-wide estimate. Its own
    // preallocation remains the authoritative space check. Once a writer is
    // active, later writers must fit beside its declared peak allocation.
    active == 0 || active.saturating_add(requested) <= available
}

fn mutation_paths_conflict(left: &str, right: &str) -> bool {
    left == right || mutation_path_contains(left, right) || mutation_path_contains(right, left)
}

fn mutation_path_contains(parent: &str, child: &str) -> bool {
    child.strip_prefix(parent).is_some_and(|suffix| {
        suffix.starts_with('/') || (parent.ends_with('/') && !suffix.is_empty())
    })
}

fn decrement(counts: &mut HashMap<String, usize>, key: &str) {
    let should_remove = if let Some(count) = counts.get_mut(key) {
        *count = count.saturating_sub(1);
        *count == 0
    } else {
        false
    };
    if should_remove {
        counts.remove(key);
    }
}

fn decrement_bytes(counts: &mut HashMap<String, u64>, key: &str, bytes: u64) {
    let should_remove = if let Some(count) = counts.get_mut(key) {
        *count = count.saturating_sub(bytes);
        *count == 0
    } else {
        false
    };
    if should_remove {
        counts.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        mutation_paths_conflict, storage_reservation_fits, AdmissionSnapshot, ResourceState,
    };
    use crate::task_pool::scheduler::routing::{
        NetworkClass, ResourceRequest, RunClass, StorageReservation,
    };
    use crate::task_pool::{
        AdmissionBlockReason, TaskPoolConfig, VolumeIoPolicy, VolumeStreamingMode,
    };
    use std::path::PathBuf;

    #[test]
    fn first_storage_writer_is_not_rejected_by_a_global_estimate() {
        assert!(storage_reservation_fits(0, u64::MAX, 1));
    }

    #[test]
    fn concurrent_storage_reservations_must_fit_current_free_space() {
        assert!(storage_reservation_fits(10, 20, 30));
        assert!(!storage_reservation_fits(10, 21, 30));
    }

    #[test]
    fn active_writer_uses_the_shared_volume_space_snapshot() {
        let active = ResourceRequest {
            storage_reservations: vec![StorageReservation {
                volume: "volume-a".to_string(),
                probe_path: PathBuf::from("volume-a"),
                bytes: 10,
            }],
            ..ResourceRequest::default()
        };
        let fitting = ResourceRequest {
            storage_reservations: vec![StorageReservation {
                volume: "volume-a".to_string(),
                probe_path: PathBuf::from("volume-a"),
                bytes: 20,
            }],
            ..ResourceRequest::default()
        };
        let too_large = ResourceRequest {
            storage_reservations: vec![StorageReservation {
                volume: "volume-a".to_string(),
                probe_path: PathBuf::from("volume-a"),
                bytes: 21,
            }],
            ..ResourceRequest::default()
        };
        let admission = AdmissionSnapshot {
            storage_available_bytes: [("volume-a".to_string(), Some(30))].into_iter().collect(),
            ..AdmissionSnapshot::default()
        };
        let mut state = ResourceState::default();
        state.acquire(&active);

        assert!(state.can_acquire(&fitting, &TaskPoolConfig::default(), &admission));
        assert!(!state.can_acquire(&too_large, &TaskPoolConfig::default(), &admission));
    }

    #[test]
    fn storage_reservations_are_released_with_task_resources() {
        let request = ResourceRequest {
            storage_reservations: vec![StorageReservation {
                volume: "volume-a".to_string(),
                probe_path: PathBuf::from("volume-a"),
                bytes: 32,
            }],
            ..ResourceRequest::default()
        };
        let mut state = ResourceState::default();

        state.acquire(&request);
        assert_eq!(state.storage_reserved_bytes.get("volume-a"), Some(&32));
        state.release(&request);
        assert!(!state.storage_reserved_bytes.contains_key("volume-a"));
    }

    #[test]
    fn mutation_paths_reject_ancestor_conflicts() {
        assert!(mutation_paths_conflict(
            "c:/games",
            "c:/games/endfield/file.bin"
        ));
        assert!(mutation_paths_conflict("/", "/tmp/file.bin"));
        assert!(mutation_paths_conflict("c:/", "c:/games/file.bin"));
    }

    #[test]
    fn mutation_paths_allow_sibling_files() {
        assert!(!mutation_paths_conflict(
            "c:/games/endfield/a.bin",
            "c:/games/endfield/b.bin"
        ));
        assert!(!mutation_paths_conflict("c:/games", "c:/games-old"));
    }
    fn assert_explanation_matches_fast_path(
        state: &ResourceState,
        request: &ResourceRequest,
        config: &TaskPoolConfig,
        admission: &AdmissionSnapshot,
    ) -> Vec<AdmissionBlockReason> {
        let reasons = state.explain_block(request, config, admission);
        assert_eq!(
            reasons.is_empty(),
            state.can_acquire(request, config, admission),
            "diagnostic path diverged from production admission: {reasons:?}"
        );
        reasons
    }

    #[test]
    fn admission_explanation_matches_fast_path_for_scalar_limits() {
        let config = TaskPoolConfig {
            cpu_slots: 1,
            blocking_slots: 1,
            network_slots: 1,
            extract_slots: 1,
            reuse_queue_limit: 1,
            ..TaskPoolConfig::default()
        };
        let admission = AdmissionSnapshot {
            queued_reuse_commits: 1,
            ..AdmissionSnapshot::default()
        };
        let mut state = ResourceState {
            cpu_in_use: 1,
            blocking_in_use: 1,
            network_in_use: 1,
            extract_in_use: 1,
            ..ResourceState::default()
        };

        let cpu = ResourceRequest {
            run: RunClass::Cpu,
            ..ResourceRequest::default()
        };
        assert_eq!(
            assert_explanation_matches_fast_path(&state, &cpu, &config, &admission),
            vec![AdmissionBlockReason::Cpu]
        );

        let blocking = ResourceRequest {
            run: RunClass::Blocking,
            ..ResourceRequest::default()
        };
        assert_eq!(
            assert_explanation_matches_fast_path(&state, &blocking, &config, &admission),
            vec![AdmissionBlockReason::Blocking]
        );

        let network = ResourceRequest {
            run: RunClass::AsyncIo,
            network: Some(NetworkClass::General),
            ..ResourceRequest::default()
        };
        assert_eq!(
            assert_explanation_matches_fast_path(&state, &network, &config, &admission),
            vec![AdmissionBlockReason::Network]
        );

        state.blocking_in_use = 0;
        let extract = ResourceRequest {
            run: RunClass::Blocking,
            extract: true,
            ..ResourceRequest::default()
        };
        assert_eq!(
            assert_explanation_matches_fast_path(&state, &extract, &config, &admission),
            vec![AdmissionBlockReason::Extract]
        );

        let reuse = ResourceRequest {
            run: RunClass::AsyncIo,
            reuse_probe: true,
            ..ResourceRequest::default()
        };
        assert_eq!(
            assert_explanation_matches_fast_path(&state, &reuse, &config, &admission),
            vec![AdmissionBlockReason::ReuseQueue]
        );
    }

    #[test]
    fn admission_explanation_reports_archive_mutation_and_storage_limits() {
        let config = TaskPoolConfig::default();
        let mut state = ResourceState::default();
        state.archive_savers.insert("save".to_owned(), 1);
        state.archive_commits.insert("commit".to_owned(), 1);
        state.mutation_paths.insert("root/active".to_owned());
        state.storage_reserved_bytes.insert("disk".to_owned(), 10);
        let admission = AdmissionSnapshot {
            storage_available_bytes: [("disk".to_owned(), Some(20))].into_iter().collect(),
            ..AdmissionSnapshot::default()
        };
        let request = ResourceRequest {
            run: RunClass::AsyncIo,
            archive_save_volumes: vec!["save".to_owned()],
            archive_commit_volumes: vec![("commit".to_owned(), false)],
            mutation_paths: vec!["root/active/file".to_owned()],
            storage_reservations: vec![StorageReservation {
                volume: "disk".to_owned(),
                probe_path: PathBuf::from("disk"),
                bytes: 11,
            }],
            ..ResourceRequest::default()
        };

        let reasons = assert_explanation_matches_fast_path(&state, &request, &config, &admission);
        assert!(reasons.contains(&AdmissionBlockReason::ArchiveSave("save".to_owned())));
        assert!(reasons.contains(&AdmissionBlockReason::ArchiveCommit("commit".to_owned())));
        assert!(reasons.contains(&AdmissionBlockReason::MutationConflict));
        assert!(reasons.contains(&AdmissionBlockReason::StorageReservation("disk".to_owned())));
    }

    #[test]
    fn admission_explanation_classifies_volume_limits_and_streaming_conflicts() {
        let config = TaskPoolConfig {
            default_volume_policy: VolumeIoPolicy::new(1, 1, 1, 2, VolumeStreamingMode::Exclusive),
            ..TaskPoolConfig::default()
        };
        let mut state = ResourceState::default();
        state.volume_reads.insert("disk".to_owned(), 1);
        state.volume_writes.insert("disk".to_owned(), 1);
        state.volume_metadata.insert("disk".to_owned(), 1);
        let request = ResourceRequest {
            run: RunClass::AsyncIo,
            read_volumes: vec!["disk".to_owned()],
            write_volumes: vec!["disk".to_owned()],
            metadata_volumes: vec!["disk".to_owned()],
            ..ResourceRequest::default()
        };

        let reasons = assert_explanation_matches_fast_path(
            &state,
            &request,
            &config,
            &AdmissionSnapshot::default(),
        );
        assert!(reasons.contains(&AdmissionBlockReason::VolumeRead("disk".to_owned())));
        assert!(reasons.contains(&AdmissionBlockReason::VolumeWrite("disk".to_owned())));
        assert!(reasons.contains(&AdmissionBlockReason::Metadata("disk".to_owned())));
        assert!(reasons.contains(&AdmissionBlockReason::VolumeStreaming("disk".to_owned())));
    }

    #[test]
    fn admission_explanation_identifies_waiting_writer_reservation() {
        let config = TaskPoolConfig {
            default_volume_policy: VolumeIoPolicy::new(4, 4, 4, 2, VolumeStreamingMode::Mixed),
            ..TaskPoolConfig::default()
        };
        let mut state = ResourceState::default();
        state.volume_reads.insert("disk".to_owned(), 1);
        let admission = AdmissionSnapshot {
            reserved_write_volumes: ["disk".to_owned()].into_iter().collect(),
            ..AdmissionSnapshot::default()
        };
        let request = ResourceRequest {
            run: RunClass::AsyncIo,
            read_volumes: vec!["disk".to_owned()],
            ..ResourceRequest::default()
        };

        assert_eq!(
            assert_explanation_matches_fast_path(&state, &request, &config, &admission),
            vec![AdmissionBlockReason::WriterReservation("disk".to_owned())]
        );
    }

    #[test]
    fn admission_explanation_is_empty_when_bundle_is_feasible() {
        let config = TaskPoolConfig::default();
        let request = ResourceRequest {
            run: RunClass::Cpu,
            network: Some(NetworkClass::Archive),
            read_volumes: vec!["read".to_owned()],
            write_volumes: vec!["write".to_owned()],
            metadata_volumes: vec!["meta".to_owned()],
            extract: true,
            ..ResourceRequest::default()
        };
        assert!(assert_explanation_matches_fast_path(
            &ResourceState::default(),
            &request,
            &config,
            &AdmissionSnapshot::default()
        )
        .is_empty());
    }
}
