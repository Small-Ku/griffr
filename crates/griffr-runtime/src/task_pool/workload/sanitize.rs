use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{
    SanitizedPath, SanitizedVolume, WorkloadAdmissionBlockReason, WorkloadResourceDemand,
    WorkloadResourceOccupancy, WorkloadStorageReservation, WorkloadVolumeOccupancy,
};
use crate::task_pool::{
    storage_volume_key, AdmissionBlockReason, ResourceOccupancy, SchedulerResourceDemand,
};

/// Deterministic, run-local content sanitizer for scheduler-visible path and volume identities.
///
/// The output IDs intentionally carry no cryptographic meaning. A trace only needs stable
/// equality/ancestry/volume relationships, so first-seen interning is sufficient and avoids
/// preserving user paths or pretending that anonymization requires a content fingerprint.
#[derive(Debug, Default)]
pub struct WorkloadSanitizer {
    volumes: BTreeMap<String, String>,
    paths: BTreeMap<String, String>,
    emitted_volumes: BTreeSet<String>,
    emitted_paths: BTreeSet<String>,
    next_volume: u64,
    next_path: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SanitizationDelta {
    pub volumes: Vec<SanitizedVolume>,
    pub paths: Vec<SanitizedPath>,
}

impl WorkloadSanitizer {
    pub fn sanitize_demand(
        &mut self,
        demand: &SchedulerResourceDemand,
    ) -> (WorkloadResourceDemand, SanitizationDelta) {
        let mut delta = SanitizationDelta::default();
        let read_volumes = self.sanitize_volumes(&demand.read_volumes, &mut delta);
        let write_volumes = self.sanitize_volumes(&demand.write_volumes, &mut delta);
        let metadata_volumes = self.sanitize_volumes(&demand.metadata_volumes, &mut delta);
        let archive_save_volumes = self.sanitize_volumes(&demand.archive_save_volumes, &mut delta);
        let archive_commit_volumes = demand
            .archive_commit_volumes
            .iter()
            .map(|(volume, exclusive)| (self.intern_volume(volume, &mut delta), *exclusive))
            .collect();
        let mutation_paths = demand
            .mutation_paths
            .iter()
            .map(|path| self.intern_path(path, &mut delta))
            .collect();
        let storage_reservations = demand
            .storage_reservations
            .iter()
            .map(|reservation| WorkloadStorageReservation {
                volume_id: self.intern_volume(&reservation.volume, &mut delta),
                bytes: reservation.bytes,
            })
            .collect();

        (
            WorkloadResourceDemand {
                cpu_on_async: demand.cpu_on_async,
                hdiff_decoder_start: demand.hdiff_decoder_start,
                run_class: demand.run_class,
                network_class: demand.network_class,
                read_volumes,
                write_volumes,
                metadata_volumes,
                archive_save_volumes,
                archive_commit_volumes,
                extract: demand.extract,
                mutation_paths,
                storage_reservations,
                reuse_probe: demand.reuse_probe,
                reuse_commit: demand.reuse_commit,
                priority_cost: demand.priority_cost,
                service_estimate: demand.service_estimate,
            },
            delta,
        )
    }

    pub fn sanitize_occupancy(
        &mut self,
        occupancy: &ResourceOccupancy,
    ) -> (WorkloadResourceOccupancy, SanitizationDelta) {
        let mut delta = SanitizationDelta::default();
        let storage_reserved_bytes = occupancy
            .storage_reserved_bytes
            .iter()
            .map(|(volume, bytes)| (self.intern_volume(volume, &mut delta), *bytes))
            .collect();
        let volumes = occupancy
            .volumes
            .iter()
            .map(|volume| WorkloadVolumeOccupancy {
                volume_id: self.intern_volume(&volume.volume, &mut delta),
                reads_used: volume.reads_used,
                reads_cap: volume.reads_cap,
                writes_used: volume.writes_used,
                writes_cap: volume.writes_cap,
                metadata_used: volume.metadata_used,
                metadata_cap: volume.metadata_cap,
                streaming_pressure_used: volume.streaming_pressure_used,
                streaming_pressure_cap: volume.streaming_pressure_cap,
            })
            .collect();

        (
            WorkloadResourceOccupancy {
                cpu_used: occupancy.cpu_used,
                cpu_cap: occupancy.cpu_cap,
                network_used: occupancy.network_used,
                network_cap: occupancy.network_cap,
                blocking_used: occupancy.blocking_used,
                blocking_cap: occupancy.blocking_cap,
                extract_used: occupancy.extract_used,
                extract_cap: occupancy.extract_cap,
                reuse_commits_used: occupancy.reuse_commits_used,
                mutation_paths_used: occupancy.mutation_paths_used,
                storage_reserved_bytes,
                volumes,
            },
            delta,
        )
    }

    pub fn sanitize_block_reasons(
        &mut self,
        reasons: &[AdmissionBlockReason],
    ) -> (Vec<WorkloadAdmissionBlockReason>, SanitizationDelta) {
        let mut delta = SanitizationDelta::default();
        let reasons = reasons
            .iter()
            .map(|reason| match reason {
                AdmissionBlockReason::Cpu => WorkloadAdmissionBlockReason::Cpu,
                AdmissionBlockReason::Blocking => WorkloadAdmissionBlockReason::Blocking,
                AdmissionBlockReason::Network => WorkloadAdmissionBlockReason::Network,
                AdmissionBlockReason::Extract => WorkloadAdmissionBlockReason::Extract,
                AdmissionBlockReason::GlobalCpu => WorkloadAdmissionBlockReason::GlobalCpu,
                AdmissionBlockReason::GlobalBlocking => {
                    WorkloadAdmissionBlockReason::GlobalBlocking
                }
                AdmissionBlockReason::GlobalNetwork => WorkloadAdmissionBlockReason::GlobalNetwork,
                AdmissionBlockReason::GlobalExtract => WorkloadAdmissionBlockReason::GlobalExtract,
                AdmissionBlockReason::HdiffDecoderMemory => {
                    WorkloadAdmissionBlockReason::HdiffDecoderMemory
                }
                AdmissionBlockReason::GlobalReuseQueue => {
                    WorkloadAdmissionBlockReason::GlobalReuseQueue
                }
                AdmissionBlockReason::GlobalFairness => {
                    WorkloadAdmissionBlockReason::GlobalFairness
                }
                AdmissionBlockReason::VolumeRead(volume) => {
                    WorkloadAdmissionBlockReason::VolumeRead(self.intern_volume(volume, &mut delta))
                }
                AdmissionBlockReason::VolumeWrite(volume) => {
                    WorkloadAdmissionBlockReason::VolumeWrite(
                        self.intern_volume(volume, &mut delta),
                    )
                }
                AdmissionBlockReason::Metadata(volume) => {
                    WorkloadAdmissionBlockReason::Metadata(self.intern_volume(volume, &mut delta))
                }
                AdmissionBlockReason::VolumeStreaming(volume) => {
                    WorkloadAdmissionBlockReason::VolumeStreaming(
                        self.intern_volume(volume, &mut delta),
                    )
                }
                AdmissionBlockReason::WriterReservation(volume) => {
                    WorkloadAdmissionBlockReason::WriterReservation(
                        self.intern_volume(volume, &mut delta),
                    )
                }
                AdmissionBlockReason::MutationConflict => {
                    WorkloadAdmissionBlockReason::MutationConflict
                }
                AdmissionBlockReason::StorageReservation(volume) => {
                    WorkloadAdmissionBlockReason::StorageReservation(
                        self.intern_volume(volume, &mut delta),
                    )
                }
                AdmissionBlockReason::ReuseQueue => WorkloadAdmissionBlockReason::ReuseQueue,
                AdmissionBlockReason::ArchiveSave(volume) => {
                    WorkloadAdmissionBlockReason::ArchiveSave(
                        self.intern_volume(volume, &mut delta),
                    )
                }
                AdmissionBlockReason::ArchiveCommit(volume) => {
                    WorkloadAdmissionBlockReason::ArchiveCommit(
                        self.intern_volume(volume, &mut delta),
                    )
                }
            })
            .collect();
        (reasons, delta)
    }

    pub(crate) fn intern_volume_for_capture(
        &mut self,
        volume: &str,
    ) -> (String, SanitizationDelta) {
        let mut delta = SanitizationDelta::default();
        let id = self.intern_volume(volume, &mut delta);
        (id, delta)
    }

    pub fn intern_path_for_test(&mut self, path: &str) -> (String, SanitizationDelta) {
        let mut delta = SanitizationDelta::default();
        let id = self.intern_path(path, &mut delta);
        (id, delta)
    }

    fn sanitize_volumes(
        &mut self,
        values: &[String],
        delta: &mut SanitizationDelta,
    ) -> Vec<String> {
        values
            .iter()
            .map(|volume| self.intern_volume(volume, delta))
            .collect()
    }

    fn intern_volume(&mut self, raw: &str, delta: &mut SanitizationDelta) -> String {
        let id = match self.volumes.get(raw) {
            Some(id) => id.clone(),
            None => {
                self.next_volume += 1;
                let id = format!("volume#{:02}", self.next_volume);
                self.volumes.insert(raw.to_owned(), id.clone());
                id
            }
        };
        if self.emitted_volumes.insert(id.clone()) {
            delta.volumes.push(SanitizedVolume {
                volume_id: id.clone(),
            });
        }
        id
    }

    fn intern_path(&mut self, raw: &str, delta: &mut SanitizationDelta) -> String {
        let volume_raw = storage_volume_key(Path::new(raw));
        let volume_id = self.intern_volume(&volume_raw, delta);
        let normalized = normalize_path(raw);
        let prefixes = path_prefixes(&normalized);
        let mut parent_id = None;
        let mut leaf_id = None;

        for prefix in prefixes {
            let id = match self.paths.get(&prefix) {
                Some(id) => id.clone(),
                None => {
                    self.next_path += 1;
                    let id = format!("path#{:06}", self.next_path);
                    self.paths.insert(prefix, id.clone());
                    id
                }
            };
            if self.emitted_paths.insert(id.clone()) {
                delta.paths.push(SanitizedPath {
                    path_id: id.clone(),
                    parent_id: parent_id.clone(),
                    volume_id: volume_id.clone(),
                });
            }
            parent_id = Some(id.clone());
            leaf_id = Some(id);
        }

        leaf_id.unwrap_or_else(|| {
            let synthetic = format!("<empty>@{volume_raw}");
            if let Some(id) = self.paths.get(&synthetic) {
                return id.clone();
            }
            self.next_path += 1;
            let id = format!("path#{:06}", self.next_path);
            self.paths.insert(synthetic, id.clone());
            if self.emitted_paths.insert(id.clone()) {
                delta.paths.push(SanitizedPath {
                    path_id: id.clone(),
                    parent_id: None,
                    volume_id,
                });
            }
            id
        })
    }
}

fn normalize_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let absolute = replaced.starts_with('/');
    let mut components = Vec::new();
    for component in replaced.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            value => components.push(value),
        }
    }
    let joined = components.join("/");
    if absolute {
        format!("/{joined}")
    } else {
        joined
    }
}

fn path_prefixes(normalized: &str) -> Vec<String> {
    let absolute = normalized.starts_with('/');
    let components: Vec<_> = normalized
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let mut prefixes = Vec::with_capacity(components.len());
    let mut current = String::new();
    for component in components {
        if current.is_empty() {
            if absolute {
                current.push('/');
            }
            current.push_str(component);
        } else {
            current.push('/');
            current.push_str(component);
        }
        prefixes.push(current.clone());
    }
    prefixes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_path_ids_preserve_parent_relationship_without_leakage() {
        let raw_parent = "/home/alice/Games/example/data";
        let raw_child = "/home/alice/Games/example/data/chunk.bin";

        let mut first = WorkloadSanitizer::default();
        let (parent_id, parent_delta) = first.intern_path_for_test(raw_parent);
        let (child_id, child_delta) = first.intern_path_for_test(raw_child);
        let mut second = WorkloadSanitizer::default();
        let (parent_id_again, _) = second.intern_path_for_test(raw_parent);
        let (child_id_again, _) = second.intern_path_for_test(raw_child);

        assert_eq!(parent_id, parent_id_again);
        assert_eq!(child_id, child_id_again);
        assert_ne!(parent_id, child_id);
        let child = child_delta.paths.last().unwrap();
        assert_eq!(child.parent_id.as_deref(), Some(parent_id.as_str()));

        let json = serde_json::to_string(&(parent_delta.paths, child_delta.paths)).unwrap();
        assert!(!json.contains("alice"));
        assert!(!json.contains("Games"));
        assert!(!json.contains("chunk.bin"));
    }

    #[test]
    fn paths_on_same_volume_keep_same_sanitized_volume() {
        let mut sanitizer = WorkloadSanitizer::default();
        let (_, first) = sanitizer.intern_path_for_test("/tmp/game/a.bin");
        let (_, second) = sanitizer.intern_path_for_test("/tmp/other/b.bin");

        let first_volume = first.paths.last().unwrap().volume_id.clone();
        let second_volume = second.paths.last().unwrap().volume_id.clone();
        assert_eq!(first_volume, second_volume);
    }
}
