use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::schema::visit_workload_records;
use super::validate::WorkloadTraceValidator;
use super::{
    MachineProfile, ObservedService, SanitizedPath, SanitizedVolume, SchedulerConfigProfile,
    ValidationReport, WorkUnitIdentity, WorkloadBatchClass, WorkloadCompletion, WorkloadEdge,
    WorkloadEventKind, WorkloadNode, WorkloadNodeId, WorkloadOccupancyAction, WorkloadRecord,
    WorkloadRecordPayload, WorkloadResourceDemand, WorkloadTrace, WorkloadTraceHeader,
};
use crate::error::{Error, Result};
use crate::task_pool::SchedulerTaskPriority;

pub const COMPACT_WORKLOAD_SCHEMA_VERSION: u32 = 5;

/// Content-free scheduler replay model reduced from a validated raw workload trace.
///
/// Raw observation-only records such as candidate probes, occupancy snapshots, wall-clock
/// timestamps, and writer statistics intentionally do not survive this reduction. Replay is
/// driven by DAG/expansion structure, resource demand, and observed service rather than by the
/// captured start timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactWorkload {
    pub schema_version: u32,
    pub source_tree: String,
    pub scheduler: SchedulerConfigProfile,
    pub machine: MachineProfile,
    pub nodes: Vec<CompactNode>,
    pub edges: Vec<WorkloadEdge>,
    pub paths: Vec<SanitizedPath>,
    pub volumes: Vec<SanitizedVolume>,
    pub work_units: Vec<CompactWorkUnit>,
    pub expansions: Vec<CompactExpansion>,
    /// Empirical coalesced-service samples retained for policies that may form different legal
    /// execution batches. These samples describe service shape, not captured admission timing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observed_batch_services: Vec<ObservedBatchService>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactNode {
    pub node: WorkloadNode,
    pub dependencies: Vec<WorkloadNodeId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactWorkUnit {
    pub identity: WorkUnitIdentity,
    pub priority: SchedulerTaskPriority,
    pub demand: WorkloadResourceDemand,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_class: Option<WorkloadBatchClass>,
    /// Relative capture time at which the runtime first reported this WorkUnit dependency-ready.
    /// Structural replay does not force admission at this timestamp; it is retained as an
    /// observation/calibration constraint for future live analysis.
    pub observed_ready_ns: u64,
    pub observed_queue_wait_ns: u64,
    pub observed_service: ObservedService,
    pub completion: WorkloadCompletion,
    pub hdiff_retention_released: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedBatchService {
    pub batch_class: WorkloadBatchClass,
    pub member_count: usize,
    pub total_storage_read_bytes: u64,
    pub max_storage_read_bytes: u64,
    pub run_time_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactExpansion {
    pub parent: WorkUnitIdentity,
    pub new_nodes: Vec<WorkloadNodeId>,
    pub new_edges: Vec<WorkloadEdge>,
}

#[derive(Debug, Default)]
struct WorkUnitBuilder {
    ready_ns: Option<u64>,
    priority: Option<SchedulerTaskPriority>,
    demand: Option<WorkloadResourceDemand>,
    queue_wait_ns: Option<u64>,
    service: Option<ObservedService>,
    completion: Option<WorkloadCompletion>,
    hdiff_retention_released: bool,
    ready_order: Option<u64>,
    batch_class: Option<WorkloadBatchClass>,
}

#[derive(Debug, Default)]
struct CompactWorkloadBuilder {
    header: Option<WorkloadTraceHeader>,
    nodes: BTreeMap<WorkloadNodeId, WorkloadNode>,
    edges: Vec<WorkloadEdge>,
    dependencies: BTreeMap<WorkloadNodeId, Vec<WorkloadNodeId>>,
    paths: Vec<SanitizedPath>,
    volumes: Vec<SanitizedVolume>,
    units: BTreeMap<WorkUnitIdentity, WorkUnitBuilder>,
    expansions: Vec<CompactExpansion>,
    ready_order: u64,
    pending_admissions: Vec<WorkUnitIdentity>,
    observed_batch_groups: Vec<Vec<WorkUnitIdentity>>,
}

impl CompactWorkloadBuilder {
    fn push(&mut self, record: &WorkloadRecord) {
        match &record.payload {
            WorkloadRecordPayload::Header(header) => self.header = Some(header.clone()),
            WorkloadRecordPayload::Node(node) => {
                self.nodes.insert(node.id.clone(), node.clone());
            }
            WorkloadRecordPayload::Edge(edge) => {
                self.dependencies
                    .entry(edge.to.clone())
                    .or_default()
                    .push(edge.from.clone());
                self.edges.push(edge.clone());
            }
            WorkloadRecordPayload::Path(path) => self.paths.push(path.clone()),
            WorkloadRecordPayload::Volume(volume) => self.volumes.push(volume.clone()),
            WorkloadRecordPayload::Event(event) => match &event.kind {
                WorkloadEventKind::Ready {
                    work_unit,
                    batch_class,
                    ..
                } => {
                    let builder = self.units.entry(work_unit.clone()).or_default();
                    builder.ready_ns = Some(event.elapsed_ns);
                    builder.ready_order = Some(self.ready_order);
                    builder.batch_class = *batch_class;
                    self.ready_order = self.ready_order.saturating_add(1);
                }
                WorkloadEventKind::Routed {
                    work_unit,
                    priority,
                    demand,
                } => {
                    let builder = self.units.entry(work_unit.clone()).or_default();
                    builder.priority = Some(*priority);
                    builder.demand = Some(demand.clone());
                }
                WorkloadEventKind::Finished {
                    work_unit,
                    completion,
                    hdiff_retention_released,
                    queue_wait_ns,
                    observed_service,
                } => {
                    let builder = self.units.entry(work_unit.clone()).or_default();
                    builder.queue_wait_ns = Some(*queue_wait_ns);
                    builder.service = Some(*observed_service);
                    builder.completion = Some(*completion);
                    builder.hdiff_retention_released = *hdiff_retention_released;
                }
                WorkloadEventKind::Expanded {
                    parent,
                    new_nodes,
                    new_edges,
                } => self.expansions.push(CompactExpansion {
                    parent: parent.clone(),
                    new_nodes: new_nodes.clone(),
                    new_edges: new_edges.clone(),
                }),
                WorkloadEventKind::Admitted { work_unit, .. } => {
                    self.pending_admissions.push(work_unit.clone());
                }
                WorkloadEventKind::Started { .. } => {
                    if !self.pending_admissions.is_empty() {
                        if self.pending_admissions.len() > 1 {
                            self.observed_batch_groups
                                .push(self.pending_admissions.clone());
                        }
                        self.pending_admissions.clear();
                    }
                }
                WorkloadEventKind::Occupancy {
                    action: WorkloadOccupancyAction::Release,
                    work_unit,
                    ..
                } => {
                    // A released admission that never started is not a batch member.
                    self.pending_admissions
                        .retain(|pending| pending != work_unit);
                }
                WorkloadEventKind::Created { .. }
                | WorkloadEventKind::Considered { .. }
                | WorkloadEventKind::Decision(_)
                | WorkloadEventKind::Occupancy { .. } => {}
            },
            WorkloadRecordPayload::Footer(_) => {}
        }
    }

    fn finish(mut self, report: ValidationReport) -> Result<CompactWorkload> {
        require_replay_authority(&report)?;
        let header = self.header.take().ok_or_else(|| Error::Message {
            context: "Compact workload error: ",
            detail: "validated trace has no header".to_owned(),
        })?;

        for deps in self.dependencies.values_mut() {
            deps.sort();
            deps.dedup();
        }
        self.edges
            .sort_by(|left, right| (&left.to, &left.from).cmp(&(&right.to, &right.from)));
        self.paths
            .sort_by(|left, right| left.path_id.cmp(&right.path_id));
        self.volumes
            .sort_by(|left, right| left.volume_id.cmp(&right.volume_id));

        let mut compact_nodes = self
            .nodes
            .into_values()
            .map(|node| CompactNode {
                dependencies: self.dependencies.remove(&node.id).unwrap_or_default(),
                node,
            })
            .collect::<Vec<_>>();
        compact_nodes.sort_by(|left, right| left.node.id.cmp(&right.node.id));

        let mut observed_batch_services = Vec::new();
        for group in &self.observed_batch_groups {
            let mut run_time_ns = None;
            let mut total_storage_read_bytes = 0u64;
            let mut max_storage_read_bytes = 0u64;
            let mut complete_success = true;
            for identity in group {
                let Some(builder) = self.units.get(identity) else {
                    complete_success = false;
                    break;
                };
                if builder.completion != Some(WorkloadCompletion::Succeeded) {
                    complete_success = false;
                    break;
                }
                let Some(service) = builder.service else {
                    complete_success = false;
                    break;
                };
                let member_run = service.run_time_ns.value;
                if let Some(expected) = run_time_ns {
                    if expected != member_run {
                        complete_success = false;
                        break;
                    }
                } else {
                    run_time_ns = Some(member_run);
                }
                let read_bytes = service.storage_read_bytes.value;
                total_storage_read_bytes = total_storage_read_bytes.saturating_add(read_bytes);
                max_storage_read_bytes = max_storage_read_bytes.max(read_bytes);
            }
            if complete_success
                && total_storage_read_bytes > 0
                && run_time_ns.is_some_and(|value| value > 0)
            {
                observed_batch_services.push(ObservedBatchService {
                    batch_class: WorkloadBatchClass::Md5Verify,
                    member_count: group.len(),
                    total_storage_read_bytes,
                    max_storage_read_bytes,
                    run_time_ns: run_time_ns.unwrap_or(1),
                });
            }
        }
        observed_batch_services.sort_by_key(|sample| {
            (
                sample.member_count,
                sample.total_storage_read_bytes,
                sample.max_storage_read_bytes,
                sample.run_time_ns,
            )
        });

        let mut compact_units = self
            .units
            .into_iter()
            .map(|(identity, builder)| build_work_unit(identity, builder))
            .collect::<Result<Vec<_>>>()?;
        compact_units.sort_by_key(|unit| unit.1);
        let compact_units = compact_units.into_iter().map(|(unit, _)| unit).collect();

        self.expansions
            .sort_by(|left, right| left.parent.cmp(&right.parent));

        Ok(CompactWorkload {
            schema_version: COMPACT_WORKLOAD_SCHEMA_VERSION,
            source_tree: header.source_tree,
            scheduler: header.scheduler,
            machine: header.machine,
            nodes: compact_nodes,
            edges: self.edges,
            paths: self.paths,
            volumes: self.volumes,
            work_units: compact_units,
            expansions: self.expansions,
            observed_batch_services,
        })
    }
}

impl CompactWorkload {
    fn reduce_records<'a>(records: impl IntoIterator<Item = &'a WorkloadRecord>) -> Result<Self> {
        let mut validator = WorkloadTraceValidator::default();
        let mut builder = CompactWorkloadBuilder::default();
        for record in records {
            validator.push(record)?;
            builder.push(record);
        }
        let report = validator.finish()?;
        builder.finish(report)
    }

    pub fn from_trace(trace: &WorkloadTrace) -> Result<Self> {
        Self::reduce_records(&trace.records)
    }

    /// Validate and reduce a raw NDJSON workload trace in one pass.
    ///
    /// Memory use is proportional to scheduler-semantic topology/WorkUnits, not to the number of
    /// observation records. This is the preferred M5E path for workstation traces.
    pub fn from_trace_reader(reader: impl BufRead) -> Result<Self> {
        let mut validator = WorkloadTraceValidator::default();
        let mut builder = CompactWorkloadBuilder::default();
        visit_workload_records(reader, |record| {
            validator.push(&record)?;
            builder.push(&record);
            Ok(())
        })?;
        let report = validator.finish()?;
        builder.finish(report)
    }

    pub fn from_trace_path(path: impl AsRef<Path>) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        Self::from_trace_reader(std::io::BufReader::new(file))
    }

    pub fn from_reader(reader: impl Read) -> Result<Self> {
        let workload = serde_json::from_reader::<_, Self>(reader)?;
        if workload.schema_version != COMPACT_WORKLOAD_SCHEMA_VERSION {
            return Err(Error::Message {
                context: "Compact workload error: ",
                detail: format!(
                    "unsupported compact schema version {}; supported version is {}",
                    workload.schema_version, COMPACT_WORKLOAD_SCHEMA_VERSION
                ),
            });
        }
        Ok(workload)
    }

    pub fn write_json(&self, writer: impl Write) -> Result<()> {
        serde_json::to_writer(writer, self)?;
        Ok(())
    }
}

fn require_replay_authority(report: &ValidationReport) -> Result<()> {
    if report.replay_authority {
        return Ok(());
    }
    Err(Error::Message {
        context: "Compact workload error: ",
        detail: format!(
            "raw trace is not replay authority: {}",
            report.disqualifications.join(", ")
        ),
    })
}

fn build_work_unit(
    identity: WorkUnitIdentity,
    builder: WorkUnitBuilder,
) -> Result<(CompactWorkUnit, u64)> {
    let identity_label = format!("{identity:?}");
    let missing = |field: &'static str| Error::Message {
        context: "Compact workload error: ",
        detail: format!("work unit {identity_label} is missing {field}"),
    };
    let order = builder.ready_order.ok_or_else(|| missing("ready event"))?;
    Ok((
        CompactWorkUnit {
            identity,
            priority: builder.priority.ok_or_else(|| missing("routed event"))?,
            demand: builder.demand.ok_or_else(|| missing("resource demand"))?,
            batch_class: builder.batch_class,
            observed_ready_ns: builder.ready_ns.ok_or_else(|| missing("ready time"))?,
            observed_queue_wait_ns: builder
                .queue_wait_ns
                .ok_or_else(|| missing("queue wait observation"))?,
            observed_service: builder.service.ok_or_else(|| missing("observed service"))?,
            completion: builder.completion.ok_or_else(|| missing("completion"))?,
            hdiff_retention_released: builder.hdiff_retention_released,
        },
        order,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_pool::workload::{
        MachineProfile, QuantitySource, SchedulerConfigProfile, ServiceQuantity, TraceFooter,
        WorkUnitPhase, WorkloadCaptureMode, WorkloadDagHint, WorkloadEvent, WorkloadNodeId,
        WorkloadRecord, WorkloadTaskOrigin, WorkloadTimeModel, WorkloadTraceHeader,
        WorkloadVolumePolicy, WorkloadVolumeStreamingMode, WORKLOAD_TRACE_SCHEMA_VERSION,
    };
    use crate::task_pool::{SchedulerRunClass, ServiceEstimate};

    fn header() -> WorkloadTraceHeader {
        WorkloadTraceHeader {
            schema_version: WORKLOAD_TRACE_SCHEMA_VERSION,
            run_id: 1,
            runner_id: 1,
            time_model: WorkloadTimeModel::MonotonicRelativeNanoseconds,
            wall_clock_start_unix_ns: Some(123),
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
                volume_policy_overrides: vec![],
            },
            machine: MachineProfile {
                os: "test".to_owned(),
                architecture: "test".to_owned(),
                available_parallelism: 1,
                md5_verify_batch_capacity: 1,
            },
        }
    }

    fn trace() -> WorkloadTrace {
        let node = WorkloadNodeId {
            run_id: 1,
            node_id: 0,
        };
        let unit = WorkUnitIdentity {
            node: node.clone(),
            task_kind: "Verify".to_owned(),
            phase: WorkUnitPhase::Generic,
            attempt: 1,
            continuation_generation: 0,
        };
        let demand = WorkloadResourceDemand {
            cpu_on_async: false,
            hdiff_decoder_start: false,
            run_class: SchedulerRunClass::Cpu,
            network_class: None,
            read_volumes: vec!["volume#01".to_owned()],
            write_volumes: vec![],
            metadata_volumes: vec![],
            archive_save_volumes: vec![],
            archive_commit_volumes: vec![],
            extract: false,
            mutation_paths: vec!["path#000001".to_owned()],
            storage_reservations: vec![],
            reuse_probe: false,
            reuse_commit: false,
            priority_cost: 10,
            service_estimate: ServiceEstimate {
                cpu_cost: 10,
                ..ServiceEstimate::default()
            },
        };
        let service = ObservedService {
            run_time_ns: ServiceQuantity::observed(50),
            cpu_cost: ServiceQuantity {
                value: 10,
                source: QuantitySource::Estimated,
            },
            network_bytes: ServiceQuantity::unknown(),
            storage_read_bytes: ServiceQuantity::unknown(),
            storage_write_bytes: ServiceQuantity::unknown(),
            metadata_ops: ServiceQuantity::unknown(),
        };
        let payloads = vec![
            WorkloadRecordPayload::Header(header()),
            WorkloadRecordPayload::Node(WorkloadNode {
                id: node.clone(),
                task_kind: "Verify".to_owned(),
                dag_hint: WorkloadDagHint {
                    origin: WorkloadTaskOrigin::Root,
                    depth: 0,
                    local_rank: None,
                },
                expansion_parent: None,
            }),
            WorkloadRecordPayload::Path(SanitizedPath {
                path_id: "path#000001".to_owned(),
                parent_id: None,
                volume_id: "volume#01".to_owned(),
            }),
            WorkloadRecordPayload::Volume(SanitizedVolume {
                volume_id: "volume#01".to_owned(),
            }),
            WorkloadRecordPayload::Event(WorkloadEvent {
                event_sequence: 0,
                elapsed_ns: 0,
                kind: WorkloadEventKind::Created { node: node.clone() },
            }),
            WorkloadRecordPayload::Event(WorkloadEvent {
                event_sequence: 1,
                elapsed_ns: 1,
                kind: WorkloadEventKind::Ready {
                    work_unit: unit.clone(),
                    dag_hint: WorkloadDagHint {
                        origin: WorkloadTaskOrigin::Root,
                        depth: 0,
                        local_rank: None,
                    },
                    batch_class: None,
                },
            }),
            WorkloadRecordPayload::Event(WorkloadEvent {
                event_sequence: 2,
                elapsed_ns: 2,
                kind: WorkloadEventKind::Routed {
                    work_unit: unit.clone(),
                    priority: SchedulerTaskPriority::Bulk,
                    demand,
                },
            }),
            WorkloadRecordPayload::Event(WorkloadEvent {
                event_sequence: 3,
                elapsed_ns: 3,
                kind: WorkloadEventKind::Admitted {
                    work_unit: unit.clone(),
                    service_estimate: ServiceEstimate::default(),
                },
            }),
            WorkloadRecordPayload::Event(WorkloadEvent {
                event_sequence: 4,
                elapsed_ns: 4,
                kind: WorkloadEventKind::Started {
                    work_unit: unit.clone(),
                },
            }),
            WorkloadRecordPayload::Event(WorkloadEvent {
                event_sequence: 5,
                elapsed_ns: 54,
                kind: WorkloadEventKind::Finished {
                    work_unit: unit,
                    hdiff_retention_released: false,
                    completion: WorkloadCompletion::Succeeded,
                    queue_wait_ns: 2,
                    observed_service: service,
                },
            }),
        ];
        let mut records = payloads
            .into_iter()
            .enumerate()
            .map(|(sequence, payload)| WorkloadRecord {
                sequence: sequence as u64,
                payload,
            })
            .collect::<Vec<_>>();
        records.push(WorkloadRecord {
            sequence: records.len() as u64,
            payload: WorkloadRecordPayload::Footer(TraceFooter {
                record_count: records.len() as u64 + 1,
                event_count: 6,
                node_count: 1,
                edge_count: 0,
                dropped_event_count: 0,
                peak_queued_events: 0,
                capture_complete: true,
                complete_for_replay: true,
                writer_error: None,
            }),
        });
        WorkloadTrace { records }
    }

    #[test]
    fn compact_reduction_keeps_scheduler_semantics_and_drops_wall_clock() {
        let compact = CompactWorkload::from_trace(&trace()).unwrap();
        assert_eq!(compact.nodes.len(), 1);
        assert_eq!(compact.work_units.len(), 1);
        assert_eq!(compact.work_units[0].observed_service.run_time_ns.value, 50);
        let json = serde_json::to_string(&compact).unwrap();
        assert!(!json.contains("wall_clock_start"));
        assert!(!json.contains("candidate_index"));
        assert!(!json.contains("123"));
    }

    #[test]
    fn compact_round_trip_is_stable() {
        let compact = CompactWorkload::from_trace(&trace()).unwrap();
        let mut bytes = Vec::new();
        compact.write_json(&mut bytes).unwrap();
        let parsed = CompactWorkload::from_reader(bytes.as_slice()).unwrap();
        assert_eq!(parsed, compact);
    }

    #[test]
    fn observed_md5_batch_service_keeps_actual_bytes_and_shared_runtime() {
        let identity = |node_id| WorkUnitIdentity {
            node: WorkloadNodeId { run_id: 1, node_id },
            task_kind: "Verify".to_owned(),
            phase: WorkUnitPhase::Generic,
            attempt: 1,
            continuation_generation: 0,
        };
        let leader = identity(0);
        let follower = identity(1);
        let mut builder = CompactWorkloadBuilder::default();
        let mut capture_header = header();
        capture_header.machine.md5_verify_batch_capacity = 3;
        builder.push(&WorkloadRecord {
            sequence: 0,
            payload: WorkloadRecordPayload::Header(capture_header),
        });
        let demand = WorkloadResourceDemand {
            cpu_on_async: false,
            hdiff_decoder_start: false,
            run_class: SchedulerRunClass::Cpu,
            network_class: None,
            read_volumes: vec!["volume#01".to_owned()],
            write_volumes: vec![],
            metadata_volumes: vec![],
            archive_save_volumes: vec![],
            archive_commit_volumes: vec![],
            extract: false,
            mutation_paths: vec![],
            storage_reservations: vec![],
            reuse_probe: false,
            reuse_commit: false,
            priority_cost: 0,
            service_estimate: ServiceEstimate::default(),
        };
        let event = |event_sequence, kind| WorkloadRecord {
            sequence: event_sequence + 1,
            payload: WorkloadRecordPayload::Event(WorkloadEvent {
                event_sequence,
                elapsed_ns: event_sequence,
                kind,
            }),
        };
        for unit in [&leader, &follower] {
            builder.push(&event(
                unit.node.node_id as u64 * 3,
                WorkloadEventKind::Ready {
                    work_unit: unit.clone(),
                    dag_hint: WorkloadDagHint {
                        origin: WorkloadTaskOrigin::Root,
                        depth: 0,
                        local_rank: None,
                    },
                    batch_class: Some(WorkloadBatchClass::Md5Verify),
                },
            ));
            builder.push(&event(
                unit.node.node_id as u64 * 3 + 1,
                WorkloadEventKind::Routed {
                    work_unit: unit.clone(),
                    priority: SchedulerTaskPriority::Bulk,
                    demand: demand.clone(),
                },
            ));
        }
        builder.push(&event(
            6,
            WorkloadEventKind::Admitted {
                work_unit: leader.clone(),
                service_estimate: ServiceEstimate::default(),
            },
        ));
        builder.push(&event(
            7,
            WorkloadEventKind::Admitted {
                work_unit: follower.clone(),
                service_estimate: ServiceEstimate::default(),
            },
        ));
        builder.push(&event(
            8,
            WorkloadEventKind::Started {
                work_unit: leader.clone(),
            },
        ));
        for (offset, unit, read_bytes) in [(9, leader, 10_u64), (10, follower, 30_u64)] {
            builder.push(&event(
                offset,
                WorkloadEventKind::Finished {
                    work_unit: unit,
                    hdiff_retention_released: false,
                    completion: WorkloadCompletion::Succeeded,
                    queue_wait_ns: 0,
                    observed_service: ObservedService {
                        run_time_ns: ServiceQuantity::observed(50),
                        cpu_cost: ServiceQuantity::unknown(),
                        network_bytes: ServiceQuantity::unknown(),
                        storage_read_bytes: ServiceQuantity::observed(read_bytes),
                        storage_write_bytes: ServiceQuantity::unknown(),
                        metadata_ops: ServiceQuantity::unknown(),
                    },
                },
            ));
        }

        let compact = builder
            .finish(ValidationReport {
                replay_authority: true,
                disqualifications: vec![],
                record_count: 0,
                event_count: 0,
                node_count: 0,
                edge_count: 0,
            })
            .unwrap();
        assert_eq!(compact.machine.md5_verify_batch_capacity, 3);
        assert_eq!(compact.observed_batch_services.len(), 1);
        assert_eq!(
            compact.observed_batch_services[0],
            ObservedBatchService {
                batch_class: WorkloadBatchClass::Md5Verify,
                member_count: 2,
                total_storage_read_bytes: 40,
                max_storage_read_bytes: 30,
                run_time_ns: 50,
            }
        );
    }

    #[test]
    fn raw_trace_streaming_reduction_matches_in_memory_reduction() {
        let trace = trace();
        let expected = CompactWorkload::from_trace(&trace).unwrap();
        let mut bytes = Vec::new();
        trace.write_ndjson(&mut bytes).unwrap();
        let actual =
            CompactWorkload::from_trace_reader(std::io::BufReader::new(bytes.as_slice())).unwrap();
        assert_eq!(actual, expected);
    }
}
