use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::super::{
    SchedulerNetworkClass, SchedulerRunClass, SchedulerTaskPriority, ServiceEstimate,
    VolumeIoPolicy, VolumeStreamingMode,
};
use crate::error::{Error, Result};

pub const WORKLOAD_TRACE_SCHEMA_VERSION: u32 = 4;
pub const DEFAULT_WORKLOAD_TRACE_CHANNEL_CAPACITY: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadCaptureConfig {
    pub path: PathBuf,
    pub mode: WorkloadCaptureMode,
    pub channel_capacity: usize,
    pub source_tree: String,
    pub workload_kind: Option<String>,
}

impl WorkloadCaptureConfig {
    pub fn streaming_strict(path: impl Into<PathBuf>, source_tree: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            mode: WorkloadCaptureMode::StreamingStrict,
            channel_capacity: DEFAULT_WORKLOAD_TRACE_CHANNEL_CAPACITY,
            source_tree: source_tree.into(),
            workload_kind: None,
        }
    }

    pub fn streaming_loss_aware(path: impl Into<PathBuf>, source_tree: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            mode: WorkloadCaptureMode::StreamingLossAware,
            channel_capacity: DEFAULT_WORKLOAD_TRACE_CHANNEL_CAPACITY,
            source_tree: source_tree.into(),
            workload_kind: None,
        }
    }

    pub fn with_workload_kind(mut self, workload_kind: impl Into<String>) -> Self {
        self.workload_kind = Some(workload_kind.into());
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadCaptureMode {
    Memory,
    StreamingStrict,
    StreamingLossAware,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadTimeModel {
    MonotonicRelativeNanoseconds,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadTraceHeader {
    pub schema_version: u32,
    pub run_id: u64,
    pub runner_id: u64,
    pub time_model: WorkloadTimeModel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_clock_start_unix_ns: Option<u64>,
    pub source_tree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workload_kind: Option<String>,
    pub capture_mode: WorkloadCaptureMode,
    pub scheduler: SchedulerConfigProfile,
    pub machine: MachineProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerConfigProfile {
    pub cpu_slots: usize,
    pub hdiff_decoder_slots: usize,
    pub blocking_slots: usize,
    pub network_slots: usize,
    pub extract_slots: usize,
    pub reuse_queue_limit: usize,
    pub volume_write_reservation_delay_ns: u64,
    pub ready_frontier_limit: usize,
    pub priority_lookahead: usize,
    pub continuation_burst: usize,
    pub default_volume_policy: WorkloadVolumePolicy,
    pub volume_policy_overrides: Vec<VolumePolicyOverride>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadVolumePolicy {
    pub read_limit: usize,
    pub write_limit: usize,
    pub metadata_limit: usize,
    pub streaming_pressure_limit: usize,
    pub streaming_mode: WorkloadVolumeStreamingMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadVolumeStreamingMode {
    Exclusive,
    Mixed,
}

impl From<VolumeIoPolicy> for WorkloadVolumePolicy {
    fn from(value: VolumeIoPolicy) -> Self {
        Self {
            read_limit: value.read_limit,
            write_limit: value.write_limit,
            metadata_limit: value.metadata_limit,
            streaming_pressure_limit: value.streaming_pressure_limit,
            streaming_mode: value.streaming_mode.into(),
        }
    }
}

impl From<VolumeStreamingMode> for WorkloadVolumeStreamingMode {
    fn from(value: VolumeStreamingMode) -> Self {
        match value {
            VolumeStreamingMode::Exclusive => Self::Exclusive,
            VolumeStreamingMode::Mixed => Self::Mixed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumePolicyOverride {
    pub volume_id: String,
    pub policy: WorkloadVolumePolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineProfile {
    pub os: String,
    pub architecture: String,
    pub available_parallelism: usize,
    /// Number of Verify work items that the runtime may coalesce into one MD5 SIMD dispatch.
    pub md5_verify_batch_capacity: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WorkloadNodeId {
    pub run_id: u64,
    pub node_id: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadTaskOrigin {
    Root,
    StaticDependency,
    DynamicExpansion,
    Continuation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadDagHint {
    pub origin: WorkloadTaskOrigin,
    pub depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_rank: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadBatchClass {
    Md5Verify,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadNode {
    pub id: WorkloadNodeId,
    pub task_kind: String,
    pub dag_hint: WorkloadDagHint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expansion_parent: Option<WorkUnitIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadEdge {
    pub from: WorkloadNodeId,
    pub to: WorkloadNodeId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkUnitPhase {
    Generic,
    HdiffPrepare,
    HdiffDecode,
    HdiffCommit,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WorkUnitIdentity {
    pub node: WorkloadNodeId,
    pub task_kind: String,
    pub phase: WorkUnitPhase,
    pub attempt: u32,
    pub continuation_generation: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuantitySource {
    Observed,
    Estimated,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceQuantity {
    pub value: u64,
    pub source: QuantitySource,
}

impl ServiceQuantity {
    pub const fn observed(value: u64) -> Self {
        Self {
            value,
            source: QuantitySource::Observed,
        }
    }

    pub const fn estimated(value: u64) -> Self {
        Self {
            value,
            source: QuantitySource::Estimated,
        }
    }

    pub const fn unknown() -> Self {
        Self {
            value: 0,
            source: QuantitySource::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedService {
    pub run_time_ns: ServiceQuantity,
    pub cpu_cost: ServiceQuantity,
    pub network_bytes: ServiceQuantity,
    pub storage_read_bytes: ServiceQuantity,
    pub storage_write_bytes: ServiceQuantity,
    pub metadata_ops: ServiceQuantity,
}

impl ObservedService {
    pub fn from_estimate(run_time_ns: u64, estimate: ServiceEstimate) -> Self {
        Self {
            run_time_ns: ServiceQuantity::observed(run_time_ns),
            cpu_cost: if estimate.cpu_cost == 0 {
                ServiceQuantity::unknown()
            } else {
                ServiceQuantity::estimated(estimate.cpu_cost)
            },
            network_bytes: if estimate.network_bytes == 0 {
                ServiceQuantity::unknown()
            } else {
                ServiceQuantity::estimated(estimate.network_bytes)
            },
            storage_read_bytes: if estimate.storage_read_bytes == 0 {
                ServiceQuantity::unknown()
            } else {
                ServiceQuantity::estimated(estimate.storage_read_bytes)
            },
            storage_write_bytes: if estimate.storage_write_bytes == 0 {
                ServiceQuantity::unknown()
            } else {
                ServiceQuantity::estimated(estimate.storage_write_bytes)
            },
            metadata_ops: if estimate.metadata_ops == 0 {
                ServiceQuantity::unknown()
            } else {
                ServiceQuantity::estimated(u64::from(estimate.metadata_ops))
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadStorageReservation {
    pub volume_id: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadResourceDemand {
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
    pub storage_reservations: Vec<WorkloadStorageReservation>,
    pub reuse_probe: bool,
    pub reuse_commit: bool,
    pub priority_cost: u64,
    pub service_estimate: ServiceEstimate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadVolumeOccupancy {
    pub volume_id: String,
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
pub struct WorkloadResourceOccupancy {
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
    pub volumes: Vec<WorkloadVolumeOccupancy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizedPath {
    pub path_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub volume_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizedVolume {
    pub volume_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadCompletion {
    Succeeded,
    Failed,
    Cancelled,
    Continued,
    Expanded,
    ExpandedThen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadOccupancyAction {
    Acquire,
    Release,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadAdmissionBlockReason {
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
pub struct WorkloadDecision {
    pub ready_frontier_len: usize,
    pub ready_backlog_len: usize,
    pub priority: SchedulerTaskPriority,
    pub candidate_index: usize,
    pub lookahead_exhausted: bool,
    pub run_class: SchedulerRunClass,
    pub network_class: Option<SchedulerNetworkClass>,
    pub batch_member: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkloadEventKind {
    Created {
        node: WorkloadNodeId,
    },
    Ready {
        work_unit: WorkUnitIdentity,
        dag_hint: WorkloadDagHint,
        /// Execution coalescing capability intrinsic to this WorkUnit. This is deliberately
        /// separate from captured scheduling decisions so replay may form a different legal
        /// batch instead of replaying the original admission timeline.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_class: Option<WorkloadBatchClass>,
    },
    Routed {
        work_unit: WorkUnitIdentity,
        priority: SchedulerTaskPriority,
        demand: WorkloadResourceDemand,
    },
    Considered {
        work_unit: WorkUnitIdentity,
        priority: SchedulerTaskPriority,
        candidate_index: usize,
        run_class: SchedulerRunClass,
        network_class: Option<SchedulerNetworkClass>,
        batch_member: bool,
        blocked_by: Vec<WorkloadAdmissionBlockReason>,
    },
    Admitted {
        work_unit: WorkUnitIdentity,
        service_estimate: ServiceEstimate,
    },
    Started {
        work_unit: WorkUnitIdentity,
    },
    Finished {
        work_unit: WorkUnitIdentity,
        completion: WorkloadCompletion,
        hdiff_retention_released: bool,
        queue_wait_ns: u64,
        observed_service: ObservedService,
    },
    Decision(WorkloadDecision),
    Occupancy {
        action: WorkloadOccupancyAction,
        work_unit: WorkUnitIdentity,
        occupancy: WorkloadResourceOccupancy,
    },
    Expanded {
        parent: WorkUnitIdentity,
        new_nodes: Vec<WorkloadNodeId>,
        new_edges: Vec<WorkloadEdge>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadEvent {
    pub event_sequence: u64,
    pub elapsed_ns: u64,
    #[serde(flatten)]
    pub kind: WorkloadEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceFooter {
    pub record_count: u64,
    pub event_count: u64,
    pub node_count: u64,
    pub edge_count: u64,
    pub dropped_event_count: u64,
    pub peak_queued_events: usize,
    pub capture_complete: bool,
    pub complete_for_replay: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum WorkloadRecordPayload {
    Header(WorkloadTraceHeader),
    Node(WorkloadNode),
    Edge(WorkloadEdge),
    Path(SanitizedPath),
    Volume(SanitizedVolume),
    Event(WorkloadEvent),
    Footer(TraceFooter),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadRecord {
    pub sequence: u64,
    #[serde(flatten)]
    pub payload: WorkloadRecordPayload,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkloadTrace {
    pub records: Vec<WorkloadRecord>,
}

pub(super) fn visit_workload_records(
    mut reader: impl BufRead,
    mut visitor: impl FnMut(WorkloadRecord) -> Result<()>,
) -> Result<()> {
    let mut line = Vec::new();
    let mut line_index = 0usize;
    loop {
        line.clear();
        let bytes = reader.read_until(b'\n', &mut line).map_err(Error::Io)?;
        if bytes == 0 {
            break;
        }
        line_index = line_index.saturating_add(1);
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let record =
            serde_json::from_slice::<WorkloadRecord>(&line).map_err(|source| Error::Message {
                context: "Workload trace parse error: ",
                detail: format!("line {line_index}: {source}"),
            })?;
        visitor(record)?;
    }
    Ok(())
}

impl WorkloadTrace {
    pub fn from_reader(reader: impl BufRead) -> Result<Self> {
        let mut records = Vec::new();
        visit_workload_records(reader, |record| {
            records.push(record);
            Ok(())
        })?;
        Ok(Self { records })
    }

    pub fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        Self::from_reader(std::io::BufReader::new(file))
    }

    pub fn write_ndjson(&self, mut writer: impl Write) -> Result<()> {
        for record in &self.records {
            serde_json::to_writer(&mut writer, record)?;
            writer.write_all(b"\n")?;
        }
        Ok(())
    }

    pub fn header(&self) -> Option<&WorkloadTraceHeader> {
        self.records
            .iter()
            .find_map(|record| match &record.payload {
                WorkloadRecordPayload::Header(header) => Some(header),
                _ => None,
            })
    }

    pub fn footer(&self) -> Option<&TraceFooter> {
        self.records
            .iter()
            .rev()
            .find_map(|record| match &record.payload {
                WorkloadRecordPayload::Footer(footer) => Some(footer),
                _ => None,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_header() -> WorkloadTraceHeader {
        WorkloadTraceHeader {
            schema_version: WORKLOAD_TRACE_SCHEMA_VERSION,
            run_id: 1,
            runner_id: 2,
            time_model: WorkloadTimeModel::MonotonicRelativeNanoseconds,
            wall_clock_start_unix_ns: Some(3),
            source_tree: "tree".to_owned(),
            workload_kind: Some("verify".to_owned()),
            capture_mode: WorkloadCaptureMode::Memory,
            scheduler: SchedulerConfigProfile {
                cpu_slots: 1,
                hdiff_decoder_slots: 2,
                blocking_slots: 1,
                network_slots: 1,
                extract_slots: 1,
                reuse_queue_limit: 1,
                volume_write_reservation_delay_ns: 15_000_000,
                ready_frontier_limit: 256,
                priority_lookahead: 64,
                continuation_burst: 4,
                default_volume_policy: WorkloadVolumePolicy {
                    read_limit: 1,
                    write_limit: 1,
                    metadata_limit: 1,
                    streaming_pressure_limit: 1,
                    streaming_mode: WorkloadVolumeStreamingMode::Mixed,
                },
                volume_policy_overrides: Vec::new(),
            },
            machine: MachineProfile {
                os: "test".to_owned(),
                architecture: "test".to_owned(),
                available_parallelism: 1,
                md5_verify_batch_capacity: 1,
            },
        }
    }

    #[test]
    fn current_header_requires_runner_and_batch_capacity() {
        let header = serde_json::to_value(test_header()).unwrap();
        let mut missing_runner = header.clone();
        missing_runner.as_object_mut().unwrap().remove("runner_id");
        assert!(serde_json::from_value::<WorkloadTraceHeader>(missing_runner).is_err());
        let mut missing_capacity = header;
        missing_capacity["machine"]
            .as_object_mut()
            .unwrap()
            .remove("md5_verify_batch_capacity");
        assert!(serde_json::from_value::<WorkloadTraceHeader>(missing_capacity).is_err());
    }

    #[test]
    fn workload_ndjson_round_trip_ignores_same_version_unknown_fields() {
        let trace = WorkloadTrace {
            records: vec![
                WorkloadRecord {
                    sequence: 0,
                    payload: WorkloadRecordPayload::Header(test_header()),
                },
                WorkloadRecord {
                    sequence: 1,
                    payload: WorkloadRecordPayload::Footer(TraceFooter {
                        record_count: 2,
                        event_count: 0,
                        node_count: 0,
                        edge_count: 0,
                        dropped_event_count: 0,
                        peak_queued_events: 0,
                        capture_complete: true,
                        complete_for_replay: true,
                        writer_error: None,
                    }),
                },
            ],
        };
        let mut payload = Vec::new();
        trace.write_ndjson(&mut payload).unwrap();
        let payload = String::from_utf8(payload).unwrap();
        let mut lines = payload.lines();
        let first = lines.next().unwrap();
        let mut first_json: serde_json::Value = serde_json::from_str(first).unwrap();
        first_json["future_additive_field"] = serde_json::json!(true);
        let modified = format!("{}\n{}\n", first_json, lines.next().unwrap());
        let parsed = WorkloadTrace::from_reader(std::io::Cursor::new(modified)).unwrap();
        assert_eq!(parsed, trace);
    }

    #[test]
    fn truncated_ndjson_is_rejected() {
        let payload = br#"{"sequence":0,"record":"header"\n"#;
        let error = WorkloadTrace::from_reader(std::io::Cursor::new(payload)).unwrap_err();
        assert!(error.to_string().contains("line 1"));
    }
}
