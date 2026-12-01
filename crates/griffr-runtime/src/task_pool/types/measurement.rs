use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const SCHEDULER_TRACE_SCHEMA_VERSION: u32 = 3;

/// Routed, per-task service estimate used only for measurement in M1.
///
/// `cpu_cost` is an intentionally unitless relative cost. The byte fields are
/// physical byte estimates and must not be populated with abstract CPU work.
/// `metadata_ops` is a coarse operation count when a task has a meaningful
/// metadata-only phase; zero means unknown/not estimated rather than free.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceEstimate {
    pub cpu_cost: u64,
    pub network_bytes: u64,
    pub storage_read_bytes: u64,
    pub storage_write_bytes: u64,
    pub metadata_ops: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageReservationDemand {
    pub volume: String,
    pub bytes: u64,
}

/// Serializable resource vector materialized when a dependency-ready task is
/// routed into the bounded scheduler frontier. It is trace evidence, not a
/// second admission authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerResourceDemand {
    pub cpu_on_async: bool,
    pub hdiff_decoder_start: bool,
    pub run_class: SchedulerRunClass,
    pub network_class: Option<SchedulerNetworkClass>,
    pub read_volumes: Vec<String>,
    pub write_volumes: Vec<String>,
    pub metadata_volumes: Vec<String>,
    pub archive_save_volumes: Vec<String>,
    pub archive_commit_volumes: Vec<(String, bool)>,
    pub extract: bool,
    pub mutation_paths: Vec<String>,
    pub storage_reservations: Vec<StorageReservationDemand>,
    pub reuse_probe: bool,
    pub reuse_commit: bool,
    /// Scalar cost used by the current scheduler ordering. This
    /// is deliberately not named or interpreted as bytes.
    pub priority_cost: u64,
    pub service_estimate: ServiceEstimate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SchedulerRunClass {
    AsyncIo,
    Cpu,
    Blocking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SchedulerNetworkClass {
    General,
    Vfs,
    Archive,
    ArchiveBackground,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SchedulerTaskPriority {
    Continuation,
    Bulk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SchedulerCompletion {
    Succeeded,
    Failed,
    Cancelled,
    Continued,
    Expanded,
    ExpandedThen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ResourceOccupancyAction {
    Acquire,
    Release,
}

/// Why a dependency-ready task could not be admitted at one scheduler probe.
///
/// Volume-bearing variants preserve the physical-volume authority already used
/// by `ResourceState`; they do not create a second resource identity model.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AdmissionBlockReason {
    Cpu,
    Blocking,
    Network,
    Extract,
    GlobalCpu,
    GlobalBlocking,
    GlobalNetwork,
    GlobalExtract,
    GlobalReuseQueue,
    HdiffDecoderMemory,
    GlobalFairness,
    VolumeRead(String),
    VolumeWrite(String),
    Metadata(String),
    VolumeStreaming(String),
    WriterReservation(String),
    MutationConflict,
    StorageReservation(String),
    ReuseQueue,
    ArchiveSave(String),
    ArchiveCommit(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeResourceOccupancy {
    pub volume: String,
    pub reads_used: usize,
    pub reads_cap: usize,
    pub writes_used: usize,
    pub writes_cap: usize,
    pub metadata_used: usize,
    pub metadata_cap: usize,
    pub streaming_pressure_used: usize,
    pub streaming_pressure_cap: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceOccupancy {
    pub cpu_used: usize,
    pub cpu_cap: usize,
    pub network_used: usize,
    pub network_cap: usize,
    pub blocking_used: usize,
    pub blocking_cap: usize,
    pub extract_used: usize,
    pub extract_cap: usize,
    pub reuse_commits_used: usize,
    pub mutation_paths_used: usize,
    pub storage_reserved_bytes: BTreeMap<String, u64>,
    pub volumes: Vec<VolumeResourceOccupancy>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeResourceOccupancyPeak {
    pub reads_used: usize,
    pub writes_used: usize,
    pub metadata_used: usize,
    pub streaming_pressure_used: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceOccupancyPeaks {
    pub cpu_used: usize,
    pub network_used: usize,
    pub blocking_used: usize,
    pub extract_used: usize,
    pub reuse_commits_used: usize,
    pub mutation_paths_used: usize,
    pub storage_reserved_bytes: BTreeMap<String, u64>,
    pub volumes: BTreeMap<String, VolumeResourceOccupancyPeak>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerTraceAggregate {
    pub created: u64,
    pub ready: u64,
    pub routed: u64,
    pub considered: u64,
    pub admitted: u64,
    pub started: u64,
    pub finished: u64,
    pub decisions: u64,
    pub lookahead_exhausted: u64,
    pub max_ready_frontier_len: usize,
    pub max_ready_backlog_len: usize,
    pub selected_candidate_indices: BTreeMap<usize, u64>,
    pub admission_blocks: BTreeMap<String, u64>,
    pub occupancy_peaks: ResourceOccupancyPeaks,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerServiceSample {
    pub node_id: usize,
    pub service_estimate: ServiceEstimate,
    pub completion: SchedulerCompletion,
    pub queue_wait_ns: u64,
    pub run_time_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerDecision {
    pub ready_frontier_len: usize,
    pub ready_backlog_len: usize,
    pub priority: SchedulerTaskPriority,
    pub candidate_index: usize,
    pub lookahead_exhausted: bool,
    pub run_class: SchedulerRunClass,
    pub network_class: Option<SchedulerNetworkClass>,
    /// True for a SIMD MD5 follower selected by the batch-member path rather
    /// than the normal priority-lookahead policy.
    pub batch_member: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SchedulerTraceEventKind {
    Created {
        node_id: usize,
    },
    Ready {
        node_id: usize,
        task_kind: String,
        continuation: bool,
    },
    Routed {
        node_id: usize,
        priority: SchedulerTaskPriority,
        demand: SchedulerResourceDemand,
    },
    Considered {
        node_id: usize,
        priority: SchedulerTaskPriority,
        candidate_index: usize,
        run_class: SchedulerRunClass,
        network_class: Option<SchedulerNetworkClass>,
        batch_member: bool,
        blocked_by: Vec<AdmissionBlockReason>,
    },
    Admitted {
        node_id: usize,
        service_estimate: ServiceEstimate,
    },
    Started {
        node_id: usize,
    },
    Finished {
        node_id: usize,
        completion: SchedulerCompletion,
        queue_wait_ns: u64,
        run_time_ns: u64,
    },
    Decision(SchedulerDecision),
    Occupancy {
        action: ResourceOccupancyAction,
        node_id: usize,
        occupancy: ResourceOccupancy,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerTraceEvent {
    /// Nanoseconds elapsed since the scheduler run began. This is a monotonic
    /// relative timestamp; wall-clock time is intentionally not part of replay.
    pub elapsed_ns: u64,
    pub kind: SchedulerTraceEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerTrace {
    pub schema_version: u32,
    pub run_id: u64,
    pub runner_id: u64,
    pub events: Vec<SchedulerTraceEvent>,
}

impl SchedulerTrace {
    pub fn new(run_id: u64, runner_id: u64) -> Self {
        Self {
            schema_version: SCHEDULER_TRACE_SCHEMA_VERSION,
            run_id,
            runner_id,
            events: Vec::new(),
        }
    }

    /// Serialize the versioned M1 measurement authority. The event timestamps
    /// remain monotonic offsets, so the payload contains no wall-clock data.
    pub fn to_json(&self) -> crate::error::Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    /// Parse a durable trace produced by [`SchedulerTrace::to_json`].
    /// Unknown schema versions fail closed instead of being silently replayed
    /// under changed measurement semantics.
    pub fn from_json(payload: &str) -> crate::error::Result<Self> {
        let trace: Self = serde_json::from_str(payload)?;
        if trace.schema_version != SCHEDULER_TRACE_SCHEMA_VERSION {
            return Err(crate::error::Error::Message {
                context: "Scheduler trace error: ",
                detail: format!(
                    "unsupported schema version {} (expected {})",
                    trace.schema_version, SCHEDULER_TRACE_SCHEMA_VERSION
                ),
            });
        }
        Ok(trace)
    }

    /// Re-aggregate scheduler decisions, blockers, and occupancy from the trace
    /// alone. This intentionally replays measurement state only; M1 does not
    /// simulate or substitute a scheduling policy.
    pub fn aggregate(&self) -> SchedulerTraceAggregate {
        let mut aggregate = SchedulerTraceAggregate::default();
        for event in &self.events {
            match &event.kind {
                SchedulerTraceEventKind::Created { .. } => aggregate.created += 1,
                SchedulerTraceEventKind::Ready { .. } => aggregate.ready += 1,
                SchedulerTraceEventKind::Routed { .. } => aggregate.routed += 1,
                SchedulerTraceEventKind::Considered { blocked_by, .. } => {
                    aggregate.considered += 1;
                    for reason in blocked_by {
                        *aggregate
                            .admission_blocks
                            .entry(admission_block_key(reason))
                            .or_default() += 1;
                    }
                }
                SchedulerTraceEventKind::Admitted { .. } => aggregate.admitted += 1,
                SchedulerTraceEventKind::Started { .. } => aggregate.started += 1,
                SchedulerTraceEventKind::Finished { .. } => aggregate.finished += 1,
                SchedulerTraceEventKind::Decision(decision) => {
                    aggregate.decisions += 1;
                    aggregate.max_ready_frontier_len = aggregate
                        .max_ready_frontier_len
                        .max(decision.ready_frontier_len);
                    aggregate.max_ready_backlog_len = aggregate
                        .max_ready_backlog_len
                        .max(decision.ready_backlog_len);
                    *aggregate
                        .selected_candidate_indices
                        .entry(decision.candidate_index)
                        .or_default() += 1;
                    if decision.lookahead_exhausted {
                        aggregate.lookahead_exhausted += 1;
                    }
                }
                SchedulerTraceEventKind::Occupancy { occupancy, .. } => {
                    aggregate.occupancy_peaks.observe(occupancy);
                }
            }
        }
        aggregate
    }

    /// Pair routed/admitted estimates with the actual scheduler wait/runtime
    /// observed by each completed task attempt. Re-admission after a dispatcher
    /// rejection simply replaces the pending estimate for that node.
    pub fn service_samples(&self) -> Vec<SchedulerServiceSample> {
        let mut pending = BTreeMap::<usize, ServiceEstimate>::new();
        let mut samples = Vec::new();
        for event in &self.events {
            match &event.kind {
                SchedulerTraceEventKind::Admitted {
                    node_id,
                    service_estimate,
                } => {
                    pending.insert(*node_id, *service_estimate);
                }
                SchedulerTraceEventKind::Finished {
                    node_id,
                    completion,
                    queue_wait_ns,
                    run_time_ns,
                } => {
                    if let Some(service_estimate) = pending.remove(node_id) {
                        samples.push(SchedulerServiceSample {
                            node_id: *node_id,
                            service_estimate,
                            completion: *completion,
                            queue_wait_ns: *queue_wait_ns,
                            run_time_ns: *run_time_ns,
                        });
                    }
                }
                _ => {}
            }
        }
        samples
    }
}

impl ResourceOccupancyPeaks {
    fn observe(&mut self, occupancy: &ResourceOccupancy) {
        self.cpu_used = self.cpu_used.max(occupancy.cpu_used);
        self.network_used = self.network_used.max(occupancy.network_used);
        self.blocking_used = self.blocking_used.max(occupancy.blocking_used);
        self.extract_used = self.extract_used.max(occupancy.extract_used);
        self.reuse_commits_used = self.reuse_commits_used.max(occupancy.reuse_commits_used);
        self.mutation_paths_used = self.mutation_paths_used.max(occupancy.mutation_paths_used);
        for (volume, bytes) in &occupancy.storage_reserved_bytes {
            self.storage_reserved_bytes
                .entry(volume.clone())
                .and_modify(|peak| *peak = (*peak).max(*bytes))
                .or_insert(*bytes);
        }
        for volume in &occupancy.volumes {
            let peak = self.volumes.entry(volume.volume.clone()).or_default();
            peak.reads_used = peak.reads_used.max(volume.reads_used);
            peak.writes_used = peak.writes_used.max(volume.writes_used);
            peak.metadata_used = peak.metadata_used.max(volume.metadata_used);
            peak.streaming_pressure_used = peak
                .streaming_pressure_used
                .max(volume.streaming_pressure_used);
        }
    }
}

fn admission_block_key(reason: &AdmissionBlockReason) -> String {
    match reason {
        AdmissionBlockReason::Cpu => "CPU".to_owned(),
        AdmissionBlockReason::Blocking => "Blocking".to_owned(),
        AdmissionBlockReason::Network => "Network".to_owned(),
        AdmissionBlockReason::Extract => "Extract".to_owned(),
        AdmissionBlockReason::GlobalCpu => "GlobalCpu".to_owned(),
        AdmissionBlockReason::GlobalBlocking => "GlobalBlocking".to_owned(),
        AdmissionBlockReason::GlobalNetwork => "GlobalNetwork".to_owned(),
        AdmissionBlockReason::GlobalExtract => "GlobalExtract".to_owned(),
        AdmissionBlockReason::GlobalReuseQueue => "GlobalReuseQueue".to_owned(),
        AdmissionBlockReason::HdiffDecoderMemory => "HdiffDecoderMemory".to_owned(),
        AdmissionBlockReason::GlobalFairness => "GlobalFairness".to_owned(),
        AdmissionBlockReason::VolumeRead(volume) => format!("VolumeRead:{volume}"),
        AdmissionBlockReason::VolumeWrite(volume) => format!("VolumeWrite:{volume}"),
        AdmissionBlockReason::Metadata(volume) => format!("Metadata:{volume}"),
        AdmissionBlockReason::VolumeStreaming(volume) => format!("VolumeStreaming:{volume}"),
        AdmissionBlockReason::WriterReservation(volume) => format!("WriterReservation:{volume}"),
        AdmissionBlockReason::MutationConflict => "MutationConflict".to_owned(),
        AdmissionBlockReason::StorageReservation(volume) => {
            format!("StorageReservation:{volume}")
        }
        AdmissionBlockReason::ReuseQueue => "ReuseQueue".to_owned(),
        AdmissionBlockReason::ArchiveSave(volume) => format!("ArchiveSave:{volume}"),
        AdmissionBlockReason::ArchiveCommit(volume) => format!("ArchiveCommit:{volume}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_trace_round_trip_reaggregates_measurement_state() {
        let mut trace = SchedulerTrace::new(7, 1);
        trace.events.push(SchedulerTraceEvent {
            elapsed_ns: 1,
            kind: SchedulerTraceEventKind::Admitted {
                node_id: 3,
                service_estimate: ServiceEstimate {
                    cpu_cost: 4,
                    network_bytes: 8,
                    storage_read_bytes: 16,
                    storage_write_bytes: 32,
                    metadata_ops: 1,
                },
            },
        });
        trace.events.push(SchedulerTraceEvent {
            elapsed_ns: 2,
            kind: SchedulerTraceEventKind::Considered {
                node_id: 4,
                priority: SchedulerTaskPriority::Bulk,
                candidate_index: 64,
                run_class: SchedulerRunClass::Cpu,
                network_class: None,
                batch_member: false,
                blocked_by: vec![AdmissionBlockReason::Cpu],
            },
        });
        trace.events.push(SchedulerTraceEvent {
            elapsed_ns: 3,
            kind: SchedulerTraceEventKind::Decision(SchedulerDecision {
                ready_frontier_len: 100,
                ready_backlog_len: 20,
                priority: SchedulerTaskPriority::Bulk,
                candidate_index: 64,
                lookahead_exhausted: true,
                run_class: SchedulerRunClass::Cpu,
                network_class: None,
                batch_member: false,
            }),
        });
        trace.events.push(SchedulerTraceEvent {
            elapsed_ns: 4,
            kind: SchedulerTraceEventKind::Occupancy {
                action: ResourceOccupancyAction::Acquire,
                node_id: 3,
                occupancy: ResourceOccupancy {
                    cpu_used: 2,
                    cpu_cap: 4,
                    network_used: 1,
                    network_cap: 4,
                    blocking_used: 0,
                    blocking_cap: 4,
                    extract_used: 0,
                    extract_cap: 2,
                    reuse_commits_used: 0,
                    mutation_paths_used: 1,
                    storage_reserved_bytes: [("disk".to_owned(), 64)].into_iter().collect(),
                    volumes: vec![VolumeResourceOccupancy {
                        volume: "disk".to_owned(),
                        reads_used: 1,
                        reads_cap: 4,
                        writes_used: 1,
                        writes_cap: 4,
                        metadata_used: 0,
                        metadata_cap: 4,
                        streaming_pressure_used: 2,
                        streaming_pressure_cap: 4,
                    }],
                },
            },
        });
        trace.events.push(SchedulerTraceEvent {
            elapsed_ns: 5,
            kind: SchedulerTraceEventKind::Finished {
                node_id: 3,
                completion: SchedulerCompletion::Succeeded,
                queue_wait_ns: 10,
                run_time_ns: 20,
            },
        });

        let payload = trace.to_json().unwrap();
        let parsed = SchedulerTrace::from_json(&payload).unwrap();
        assert_eq!(parsed, trace);
        let aggregate = parsed.aggregate();
        assert_eq!(aggregate.considered, 1);
        assert_eq!(aggregate.decisions, 1);
        assert_eq!(aggregate.lookahead_exhausted, 1);
        assert_eq!(aggregate.selected_candidate_indices.get(&64), Some(&1));
        assert_eq!(aggregate.admission_blocks.get("CPU"), Some(&1));
        assert_eq!(aggregate.occupancy_peaks.cpu_used, 2);
        assert_eq!(aggregate.occupancy_peaks.storage_reserved_bytes["disk"], 64);
        assert_eq!(parsed.service_samples().len(), 1);
        assert_eq!(parsed.service_samples()[0].run_time_ns, 20);
    }

    #[test]
    fn durable_trace_requires_runner_identity() {
        let trace = SchedulerTrace::new(9, 17);
        let payload = trace.to_json().unwrap();
        let parsed = SchedulerTrace::from_json(&payload).unwrap();
        assert_eq!(parsed.run_id, 9);
        assert_eq!(parsed.runner_id, 17);

        let missing_runner = format!(
            r#"{{"schema_version":{},"run_id":3,"events":[]}}"#,
            SCHEDULER_TRACE_SCHEMA_VERSION
        );
        assert!(SchedulerTrace::from_json(&missing_runner).is_err());
    }

    #[test]
    fn durable_trace_rejects_unknown_schema_version() {
        let payload = SchedulerTrace {
            schema_version: SCHEDULER_TRACE_SCHEMA_VERSION + 1,
            run_id: 1,
            runner_id: 1,
            events: Vec::new(),
        }
        .to_json()
        .unwrap();
        let error = SchedulerTrace::from_json(&payload).unwrap_err().to_string();
        assert!(error.contains("unsupported schema version"));
    }
}
