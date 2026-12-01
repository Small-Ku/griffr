use std::collections::{BTreeMap, BTreeSet};

use super::retention::DecoderRetention;
use super::{
    TraceFooter, WorkUnitIdentity, WorkUnitPhase, WorkloadCompletion, WorkloadEventKind,
    WorkloadNodeId, WorkloadOccupancyAction, WorkloadRecord, WorkloadRecordPayload, WorkloadTrace,
    WORKLOAD_TRACE_SCHEMA_VERSION,
};
use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationReport {
    pub replay_authority: bool,
    pub disqualifications: Vec<String>,
    pub record_count: u64,
    pub event_count: u64,
    pub node_count: u64,
    pub edge_count: u64,
}

#[derive(Debug, Default)]
struct LifecycleState {
    ready: bool,
    admitted: bool,
    started: bool,
    finished: bool,
    decoder_start: Option<bool>,
    retention_before_admission: Option<DecoderRetention>,
}

#[derive(Debug, Default)]
struct NodeLifecycle {
    next_generation: Option<u32>,
    retention: DecoderRetention,
}

/// Incremental validator for a workload trace.
///
/// The recorder emits topology records before any event that references them, so validation can
/// remain bounded by scheduler-semantic state (nodes, edges, WorkUnits) instead of retaining every
/// observation event. This is important for live traces where candidate probes can number in the
/// millions.
#[derive(Debug, Default)]
pub(super) struct WorkloadTraceValidator {
    header_seen: bool,
    footer: Option<TraceFooter>,
    decoder_slots: usize,
    retained_decoders: usize,
    record_count: u64,
    event_count: u64,
    expected_event_sequence: u64,
    last_event_elapsed_ns: Option<u64>,
    nodes: BTreeSet<WorkloadNodeId>,
    edges: BTreeSet<(WorkloadNodeId, WorkloadNodeId)>,
    created: BTreeMap<WorkloadNodeId, NodeLifecycle>,
    lifecycle: BTreeMap<WorkUnitIdentity, LifecycleState>,
}

impl WorkloadTraceValidator {
    pub(super) fn push(&mut self, record: &WorkloadRecord) -> Result<()> {
        if self.footer.is_some() {
            return validation_error("record appears after terminal footer");
        }

        let expected_sequence = self.record_count;
        if record.sequence != expected_sequence {
            return validation_error(format!(
                "record sequence is not contiguous at index {expected_sequence}: found {}",
                record.sequence
            ));
        }
        if expected_sequence == 0 && !matches!(record.payload, WorkloadRecordPayload::Header(_)) {
            return validation_error("first record is not a header");
        }
        self.record_count = self.record_count.saturating_add(1);

        match &record.payload {
            WorkloadRecordPayload::Header(header) => {
                if self.header_seen || expected_sequence != 0 {
                    return validation_error("trace contains more than one header");
                }
                if header.schema_version != WORKLOAD_TRACE_SCHEMA_VERSION {
                    return validation_error(format!(
                        "unsupported schema version {}; supported version is {}",
                        header.schema_version, WORKLOAD_TRACE_SCHEMA_VERSION
                    ));
                }
                self.decoder_slots = header.scheduler.hdiff_decoder_slots;
                self.header_seen = true;
            }
            WorkloadRecordPayload::Node(node) => {
                if !self.nodes.insert(node.id.clone()) {
                    return validation_error(format!(
                        "node {:?} appears more than once in topology",
                        node.id
                    ));
                }
                if let Some(parent) = &node.expansion_parent {
                    require_work_unit_node(&self.nodes, parent)?;
                }
            }
            WorkloadRecordPayload::Edge(edge) => {
                if !self.nodes.contains(&edge.from) {
                    return validation_error(format!(
                        "edge references missing dependency node {:?}",
                        edge.from
                    ));
                }
                if !self.nodes.contains(&edge.to) {
                    return validation_error(format!(
                        "edge references missing dependent node {:?}",
                        edge.to
                    ));
                }
                if edge.from == edge.to {
                    return validation_error(format!("self-dependency on node {:?}", edge.from));
                }
                self.edges.insert((edge.from.clone(), edge.to.clone()));
            }
            WorkloadRecordPayload::Event(event) => {
                self.validate_event(event)?;
            }
            WorkloadRecordPayload::Footer(footer) => {
                self.footer = Some(footer.clone());
            }
            WorkloadRecordPayload::Path(_) | WorkloadRecordPayload::Volume(_) => {}
        }
        Ok(())
    }

    fn validate_event(&mut self, event: &super::WorkloadEvent) -> Result<()> {
        self.event_count = self.event_count.saturating_add(1);
        if event.event_sequence != self.expected_event_sequence {
            return validation_error(format!(
                "event sequence is not contiguous: expected {}, found {}",
                self.expected_event_sequence, event.event_sequence
            ));
        }
        self.expected_event_sequence = self.expected_event_sequence.saturating_add(1);
        if let Some(previous) = self.last_event_elapsed_ns {
            if event.elapsed_ns < previous {
                return validation_error(format!(
                    "event monotonic time moved backwards: previous {previous}, found {}",
                    event.elapsed_ns
                ));
            }
        }
        self.last_event_elapsed_ns = Some(event.elapsed_ns);

        match &event.kind {
            WorkloadEventKind::Created { node } => {
                require_node(&self.nodes, node)?;
                let initial = NodeLifecycle {
                    next_generation: Some(0),
                    ..Default::default()
                };
                if self.created.insert(node.clone(), initial).is_some() {
                    return validation_error(format!("node {:?} was created more than once", node));
                }
            }
            WorkloadEventKind::Ready { work_unit, .. } => {
                require_work_unit_node(&self.nodes, work_unit)?;
                let Some(node) = self.created.get_mut(&work_unit.node) else {
                    return validation_error(format!(
                        "work unit {work_unit:?} became ready before creation"
                    ));
                };
                if node.next_generation.take() != Some(work_unit.continuation_generation) {
                    return validation_error(format!(
                        "invalid continuation generation for {work_unit:?}"
                    ));
                }
                let state = self.lifecycle.entry(work_unit.clone()).or_default();
                if state.ready {
                    return validation_error(format!(
                        "work unit {:?} became ready twice",
                        work_unit
                    ));
                }
                state.ready = true;
            }
            WorkloadEventKind::Routed {
                work_unit, demand, ..
            } => {
                require_ready(&self.lifecycle, work_unit, "routed")?;
                if demand.hdiff_decoder_start && work_unit.phase != WorkUnitPhase::HdiffDecode {
                    return validation_error(format!(
                        "non-decode resource demand for {work_unit:?}"
                    ));
                }
                self.lifecycle.get_mut(work_unit).unwrap().decoder_start =
                    Some(demand.hdiff_decoder_start);
            }
            WorkloadEventKind::Considered { work_unit, .. } => {
                require_ready(&self.lifecycle, work_unit, "considered")?;
            }
            WorkloadEventKind::Admitted { work_unit, .. } => {
                require_ready(&self.lifecycle, work_unit, "admitted")?;
                let state = self.lifecycle.get_mut(work_unit).unwrap();
                if state.admitted || state.started || state.finished {
                    return validation_error(format!(
                        "invalid duplicate/out-of-order admission for {:?}",
                        work_unit
                    ));
                }
                if work_unit.phase == WorkUnitPhase::HdiffDecode && state.decoder_start.is_none() {
                    return validation_error(format!(
                        "missing routed decoder demand for {work_unit:?}"
                    ));
                }
                let node = self.created.get_mut(&work_unit.node).unwrap();
                let before = node.retention;
                if let Err(reason) = node
                    .retention
                    .admit(work_unit.phase, state.decoder_start.unwrap_or(false))
                {
                    return validation_error(format!("{reason} for {work_unit:?}"));
                }
                if state.decoder_start == Some(true) {
                    if self.retained_decoders >= self.decoder_slots {
                        return validation_error(format!(
                            "decoder retention exceeds recorded capacity for {work_unit:?}"
                        ));
                    }
                    self.retained_decoders += 1;
                }
                state.admitted = true;
                state.retention_before_admission = Some(before);
            }
            WorkloadEventKind::Started { work_unit } => {
                let Some(state) = self.lifecycle.get_mut(work_unit) else {
                    return validation_error(format!("start before ready for {:?}", work_unit));
                };
                if !state.admitted {
                    return validation_error(format!("start before admission for {:?}", work_unit));
                }
                if state.started || state.finished {
                    return validation_error(format!(
                        "duplicate/out-of-order start for {:?}",
                        work_unit
                    ));
                }
                state.started = true;
                state.retention_before_admission = None;
            }
            WorkloadEventKind::Finished {
                work_unit,
                completion,
                hdiff_retention_released,
                ..
            } => {
                let Some(state) = self.lifecycle.get_mut(work_unit) else {
                    return validation_error(format!("finish before ready for {:?}", work_unit));
                };
                if !state.started {
                    return validation_error(format!("finish before start for {:?}", work_unit));
                }
                if state.finished {
                    return validation_error(format!("duplicate finish for {:?}", work_unit));
                }
                state.finished = true;
                let node = self.created.get_mut(&work_unit.node).unwrap();
                if let Err(reason) =
                    node.retention
                        .finish(work_unit.phase, *completion, *hdiff_retention_released)
                {
                    return validation_error(format!("{reason} for {work_unit:?}"));
                }
                if *hdiff_retention_released {
                    self.retained_decoders -= 1;
                }
                if matches!(
                    completion,
                    WorkloadCompletion::Continued | WorkloadCompletion::ExpandedThen
                ) {
                    node.next_generation = Some(
                        work_unit
                            .continuation_generation
                            .checked_add(1)
                            .ok_or_else(|| Error::Message {
                                context: "Workload trace validation error: ",
                                detail: format!(
                                    "continuation generation overflow for {work_unit:?}"
                                ),
                            })?,
                    );
                }
            }
            WorkloadEventKind::Decision(_) => {}
            WorkloadEventKind::Occupancy {
                work_unit, action, ..
            } => {
                require_work_unit_node(&self.nodes, work_unit)?;
                if *action == WorkloadOccupancyAction::Release {
                    if let Some(state) = self.lifecycle.get_mut(work_unit) {
                        if !state.started {
                            // Dispatch can reject an admitted blocking job before
                            // it starts. The coordinator restores the same WorkUnit
                            // to the queue, rather than advancing its generation.
                            let Some(before) = state.retention_before_admission.take() else {
                                return validation_error(format!(
                                    "release before admission for {work_unit:?}"
                                ));
                            };
                            let node = self.created.get_mut(&work_unit.node).unwrap();
                            node.retention = before;
                            if state.decoder_start == Some(true) {
                                self.retained_decoders -= 1;
                            }
                            state.admitted = false;
                        }
                    }
                }
            }
            WorkloadEventKind::Expanded {
                parent,
                new_nodes,
                new_edges,
            } => {
                require_work_unit_node(&self.nodes, parent)?;
                for node in new_nodes {
                    require_node(&self.nodes, node)?;
                }
                for edge in new_edges {
                    require_node(&self.nodes, &edge.from)?;
                    require_node(&self.nodes, &edge.to)?;
                    if !self.edges.contains(&(edge.from.clone(), edge.to.clone())) {
                        return validation_error(format!(
                            "expansion event references edge {:?}->{:?} absent from topology",
                            edge.from, edge.to
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn finish(self) -> Result<ValidationReport> {
        if self.record_count == 0 {
            return validation_error("trace is empty");
        }
        if !self.header_seen {
            return validation_error("first record is not a header");
        }
        let Some(footer) = self.footer else {
            return validation_error("trace is missing a terminal footer");
        };

        if footer.capture_complete && footer.dropped_event_count == 0 {
            for (work_unit, state) in &self.lifecycle {
                if (state.admitted || work_unit.phase == WorkUnitPhase::HdiffCommit)
                    && !state.finished
                {
                    return validation_error(format!(
                        "work unit {work_unit:?} was admitted but has no finish event"
                    ));
                }
            }
            for (id, node) in &self.created {
                if node.retention.is_held() {
                    return validation_error(format!("dangling decoder retention for {id:?}"));
                }
                if node
                    .next_generation
                    .is_some_and(|generation| generation > 0)
                {
                    return validation_error(format!("missing promised continuation for {id:?}"));
                }
            }
        }

        let actual_node_count = u64::try_from(self.nodes.len()).unwrap_or(u64::MAX);
        let actual_edge_count = u64::try_from(self.edges.len()).unwrap_or(u64::MAX);
        if footer.record_count != self.record_count {
            return validation_error(format!(
                "footer record_count {} does not match {}",
                footer.record_count, self.record_count
            ));
        }
        if footer.event_count != self.event_count {
            return validation_error(format!(
                "footer event_count {} does not match {}",
                footer.event_count, self.event_count
            ));
        }
        if footer.node_count != actual_node_count {
            return validation_error(format!(
                "footer node_count {} does not match {actual_node_count}",
                footer.node_count
            ));
        }
        if footer.edge_count != actual_edge_count {
            return validation_error(format!(
                "footer edge_count {} does not match {actual_edge_count}",
                footer.edge_count
            ));
        }

        let mut disqualifications = Vec::new();
        if !footer.capture_complete {
            disqualifications.push("capture_complete=false".to_owned());
        }
        if footer.dropped_event_count != 0 {
            disqualifications.push(format!(
                "dropped_event_count={}",
                footer.dropped_event_count
            ));
        }
        if footer.writer_error.is_some() {
            disqualifications.push("writer_error present".to_owned());
        }
        if !footer.complete_for_replay {
            disqualifications.push("complete_for_replay=false".to_owned());
        }

        Ok(ValidationReport {
            replay_authority: disqualifications.is_empty(),
            disqualifications,
            record_count: self.record_count,
            event_count: self.event_count,
            node_count: actual_node_count,
            edge_count: actual_edge_count,
        })
    }
}

pub fn validate_workload_trace(trace: &WorkloadTrace) -> Result<ValidationReport> {
    let mut validator = WorkloadTraceValidator::default();
    for record in &trace.records {
        validator.push(record)?;
    }
    validator.finish()
}

fn require_node(nodes: &BTreeSet<WorkloadNodeId>, node: &WorkloadNodeId) -> Result<()> {
    if nodes.contains(node) {
        Ok(())
    } else {
        validation_error(format!("event references missing node {node:?}"))
    }
}

fn require_work_unit_node(
    nodes: &BTreeSet<WorkloadNodeId>,
    work_unit: &WorkUnitIdentity,
) -> Result<()> {
    require_node(nodes, &work_unit.node)
}

fn require_ready(
    lifecycle: &BTreeMap<WorkUnitIdentity, LifecycleState>,
    work_unit: &WorkUnitIdentity,
    action: &str,
) -> Result<()> {
    if lifecycle.get(work_unit).is_some_and(|state| state.ready) {
        Ok(())
    } else {
        validation_error(format!("{action} before ready for {work_unit:?}"))
    }
}

fn validation_error<T>(detail: impl Into<String>) -> Result<T> {
    Err(Error::Message {
        context: "Workload trace validation error: ",
        detail: detail.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_pool::workload::{
        MachineProfile, SchedulerConfigProfile, TraceFooter, WorkUnitPhase, WorkloadCaptureMode,
        WorkloadDagHint, WorkloadEvent, WorkloadNode, WorkloadRecord, WorkloadTaskOrigin,
        WorkloadTimeModel, WorkloadTraceHeader, WorkloadVolumePolicy, WorkloadVolumeStreamingMode,
    };

    fn header(version: u32) -> WorkloadTraceHeader {
        WorkloadTraceHeader {
            schema_version: version,
            run_id: 1,
            runner_id: 1,
            time_model: WorkloadTimeModel::MonotonicRelativeNanoseconds,
            wall_clock_start_unix_ns: None,
            source_tree: "tree".to_owned(),
            workload_kind: Some("test".to_owned()),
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

    fn node() -> WorkloadNodeId {
        WorkloadNodeId {
            run_id: 1,
            node_id: 0,
        }
    }

    fn unit() -> WorkUnitIdentity {
        WorkUnitIdentity {
            node: node(),
            task_kind: "Verify".to_owned(),
            phase: WorkUnitPhase::Generic,
            attempt: 1,
            continuation_generation: 0,
        }
    }

    fn valid_trace() -> WorkloadTrace {
        let node_id = node();
        let unit = unit();
        let payloads = vec![
            WorkloadRecordPayload::Header(header(WORKLOAD_TRACE_SCHEMA_VERSION)),
            WorkloadRecordPayload::Node(WorkloadNode {
                id: node_id.clone(),
                task_kind: "Verify".to_owned(),
                dag_hint: WorkloadDagHint {
                    origin: WorkloadTaskOrigin::Root,
                    depth: 0,
                    local_rank: None,
                },
                expansion_parent: None,
            }),
            WorkloadRecordPayload::Event(super::super::WorkloadEvent {
                event_sequence: 0,
                elapsed_ns: 0,
                kind: WorkloadEventKind::Created { node: node_id },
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
                kind: WorkloadEventKind::Admitted {
                    work_unit: unit.clone(),
                    service_estimate: Default::default(),
                },
            }),
            WorkloadRecordPayload::Event(WorkloadEvent {
                event_sequence: 3,
                elapsed_ns: 3,
                kind: WorkloadEventKind::Started {
                    work_unit: unit.clone(),
                },
            }),
            WorkloadRecordPayload::Event(WorkloadEvent {
                event_sequence: 4,
                elapsed_ns: 4,
                kind: WorkloadEventKind::Finished {
                    work_unit: unit,
                    hdiff_retention_released: false,
                    completion: WorkloadCompletion::Succeeded,
                    queue_wait_ns: 1,
                    observed_service: super::super::ObservedService::from_estimate(
                        1,
                        Default::default(),
                    ),
                },
            }),
        ];
        let mut records: Vec<_> = payloads
            .into_iter()
            .enumerate()
            .map(|(sequence, payload)| WorkloadRecord {
                sequence: sequence as u64,
                payload,
            })
            .collect();
        records.push(WorkloadRecord {
            sequence: records.len() as u64,
            payload: WorkloadRecordPayload::Footer(TraceFooter {
                record_count: records.len() as u64 + 1,
                event_count: 5,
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
    fn valid_trace_has_replay_authority() {
        let report = validate_workload_trace(&valid_trace()).unwrap();
        assert!(report.replay_authority);
    }

    #[test]
    fn unsupported_version_is_rejected() {
        let mut trace = valid_trace();
        if let WorkloadRecordPayload::Header(header) = &mut trace.records[0].payload {
            header.schema_version = WORKLOAD_TRACE_SCHEMA_VERSION + 1;
        }
        assert!(validate_workload_trace(&trace)
            .unwrap_err()
            .to_string()
            .contains("unsupported schema version"));
    }

    #[test]
    fn invalid_node_reference_is_rejected() {
        let mut trace = valid_trace();
        if let WorkloadRecordPayload::Event(event) = &mut trace.records[2].payload {
            event.kind = WorkloadEventKind::Created {
                node: WorkloadNodeId {
                    run_id: 1,
                    node_id: 999,
                },
            };
        }
        assert!(validate_workload_trace(&trace)
            .unwrap_err()
            .to_string()
            .contains("missing node"));
    }

    #[test]
    fn invalid_dependency_reference_is_rejected() {
        let mut trace = valid_trace();
        trace.records.insert(
            2,
            WorkloadRecord {
                sequence: 2,
                payload: WorkloadRecordPayload::Edge(super::super::WorkloadEdge {
                    from: WorkloadNodeId {
                        run_id: 1,
                        node_id: 999,
                    },
                    to: node(),
                }),
            },
        );
        for (sequence, record) in trace.records.iter_mut().enumerate() {
            record.sequence = sequence as u64;
        }
        let record_count = trace.records.len() as u64;
        if let WorkloadRecordPayload::Footer(footer) =
            &mut trace.records.last_mut().unwrap().payload
        {
            footer.record_count = record_count;
            footer.edge_count = 1;
        }
        assert!(validate_workload_trace(&trace)
            .unwrap_err()
            .to_string()
            .contains("missing dependency node"));
    }

    #[test]
    fn invalid_lifecycle_is_rejected() {
        let mut trace = valid_trace();
        if let WorkloadRecordPayload::Event(event) = &mut trace.records[4].payload {
            event.kind = WorkloadEventKind::Started { work_unit: unit() };
        }
        assert!(validate_workload_trace(&trace)
            .unwrap_err()
            .to_string()
            .contains("start before admission"));
    }

    #[test]
    fn missing_footer_is_rejected() {
        let mut trace = valid_trace();
        trace.records.pop();
        assert!(validate_workload_trace(&trace)
            .unwrap_err()
            .to_string()
            .contains("missing a terminal footer"));
    }

    #[test]
    fn non_monotonic_event_time_is_rejected() {
        let mut trace = valid_trace();
        if let WorkloadRecordPayload::Event(event) = &mut trace.records[4].payload {
            event.elapsed_ns = 0;
        }
        assert!(validate_workload_trace(&trace)
            .unwrap_err()
            .to_string()
            .contains("monotonic time moved backwards"));
    }

    #[test]
    fn dropped_events_disqualify_replay_authority() {
        let mut trace = valid_trace();
        if let WorkloadRecordPayload::Footer(footer) =
            &mut trace.records.last_mut().unwrap().payload
        {
            footer.dropped_event_count = 2;
            footer.complete_for_replay = false;
        }
        let report = validate_workload_trace(&trace).unwrap();
        assert!(!report.replay_authority);
        assert!(report
            .disqualifications
            .iter()
            .any(|reason| reason.contains("dropped_event_count=2")));
    }
}
