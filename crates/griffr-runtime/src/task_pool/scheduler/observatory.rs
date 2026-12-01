use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::super::graph::{DagHint, ReadyTask, TaskGraph, TaskOrigin, TaskRun};
use super::queue::{CONTINUATION_BURST, PRIORITY_LOOKAHEAD};
use super::routing::{NetworkClass, ResourceRequest, RunClass};
use super::TaskPriority;
use crate::error::{Error, Result};
use crate::task_pool::{
    AdmissionBlockReason, MachineProfile, NodeId, ResourceOccupancy, ResourceOccupancyAction,
    SchedulerCompletion, SchedulerConfigProfile, SchedulerDecision, SchedulerNetworkClass,
    SchedulerResourceDemand, SchedulerRunClass, SchedulerTaskPriority, SchedulerTrace,
    SchedulerTraceEvent, SchedulerTraceEventKind, ServiceEstimate, StorageReservationDemand, Task,
    TaskPoolConfig, TraceSink, TraceSinkFinish, VolumePolicyOverride, WorkUnitIdentity,
    WorkUnitPhase, WorkloadCaptureConfig, WorkloadCaptureMode, WorkloadCompletion, WorkloadDagHint,
    WorkloadDecision, WorkloadEdge, WorkloadEvent, WorkloadEventKind, WorkloadNode, WorkloadNodeId,
    WorkloadOccupancyAction, WorkloadRecordPayload, WorkloadSanitizer, WorkloadTaskOrigin,
    WorkloadTimeModel, WorkloadTraceHeader, WORKLOAD_TRACE_SCHEMA_VERSION,
};

static NEXT_TRACE_RUN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub(super) struct SchedulerTraceRecorder {
    active: Option<ActiveTrace>,
    workload: Option<ActiveWorkloadTrace>,
    workload_error: Option<String>,
    run_id: Option<u64>,
    runner_id: u64,
    started_at: Instant,
}

#[derive(Debug)]
struct ActiveTrace {
    started_at: Instant,
    trace: SchedulerTrace,
}

#[derive(Debug)]
struct ActiveWorkloadTrace {
    sink: TraceSink,
    sanitizer: WorkloadSanitizer,
    run_id: u64,
    next_event_sequence: u64,
    generations: HashMap<usize, u32>,
    work_units: HashMap<usize, WorkUnitIdentity>,
    service_estimates: HashMap<usize, ServiceEstimate>,
}

impl SchedulerTraceRecorder {
    #[cfg(test)]
    pub(super) fn new(enabled: bool, started_at: Instant) -> Self {
        Self::new_for_runner(enabled, started_at, 1)
    }

    pub(super) fn new_for_runner(enabled: bool, started_at: Instant, runner_id: u64) -> Self {
        let run_id = enabled.then(|| NEXT_TRACE_RUN_ID.fetch_add(1, Ordering::Relaxed));
        let active = run_id.map(|run_id| ActiveTrace {
            started_at,
            trace: SchedulerTrace::new(run_id, runner_id),
        });
        Self {
            active,
            workload: None,
            workload_error: None,
            run_id,
            runner_id,
            started_at,
        }
    }

    pub(super) fn enable_workload_capture(
        &mut self,
        capture: Option<&WorkloadCaptureConfig>,
        config: &TaskPoolConfig,
        hdiff_decoder_slots: usize,
    ) -> Result<()> {
        let Some(capture) = capture else {
            return Ok(());
        };
        let run_id = *self
            .run_id
            .get_or_insert_with(|| NEXT_TRACE_RUN_ID.fetch_add(1, Ordering::Relaxed));
        let mut sanitizer = WorkloadSanitizer::default();
        let mut volume_policy_overrides = Vec::with_capacity(config.volume_policies.len());
        let mut initial_sanitized_records = Vec::new();
        for (raw_volume, policy) in &config.volume_policies {
            let (volume_id, delta) = sanitizer.intern_volume_for_capture(raw_volume);
            initial_sanitized_records
                .extend(delta.volumes.into_iter().map(WorkloadRecordPayload::Volume));
            initial_sanitized_records
                .extend(delta.paths.into_iter().map(WorkloadRecordPayload::Path));
            volume_policy_overrides.push(VolumePolicyOverride {
                volume_id,
                policy: (*policy).into(),
            });
        }
        let wall_clock_start_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|duration| u64::try_from(duration.as_nanos()).ok());
        let header = WorkloadTraceHeader {
            schema_version: WORKLOAD_TRACE_SCHEMA_VERSION,
            run_id,
            runner_id: self.runner_id,
            time_model: WorkloadTimeModel::MonotonicRelativeNanoseconds,
            wall_clock_start_unix_ns,
            source_tree: capture.source_tree.clone(),
            workload_kind: capture.workload_kind.clone(),
            capture_mode: capture.mode,
            scheduler: SchedulerConfigProfile {
                cpu_slots: config.cpu_slots,
                hdiff_decoder_slots,
                blocking_slots: config.blocking_slots,
                network_slots: config.network_slots,
                extract_slots: config.extract_slots,
                reuse_queue_limit: config.reuse_queue_limit,
                volume_write_reservation_delay_ns: duration_ns(
                    config.volume_write_reservation_delay,
                ),
                ready_frontier_limit: config.ready_frontier_limit(),
                priority_lookahead: PRIORITY_LOOKAHEAD,
                continuation_burst: CONTINUATION_BURST,
                default_volume_policy: config.default_volume_policy.into(),
                volume_policy_overrides,
            },
            machine: MachineProfile {
                os: std::env::consts::OS.to_owned(),
                architecture: std::env::consts::ARCH.to_owned(),
                available_parallelism: std::thread::available_parallelism()
                    .map(|value| value.get())
                    .unwrap_or(1),
                md5_verify_batch_capacity: super::super::verify::md5_verify_batch_capacity(),
            },
        };
        let sink = match capture.mode {
            WorkloadCaptureMode::Memory => TraceSink::memory(header)?,
            WorkloadCaptureMode::StreamingStrict | WorkloadCaptureMode::StreamingLossAware => {
                let path = unique_capture_path(&capture.path, run_id);
                TraceSink::streaming(path, header, capture.channel_capacity)?
            }
        };
        self.workload = Some(ActiveWorkloadTrace {
            sink,
            sanitizer,
            run_id,
            next_event_sequence: 0,
            generations: HashMap::new(),
            work_units: HashMap::new(),
            service_estimates: HashMap::new(),
        });
        for record in initial_sanitized_records {
            self.workload_record(record);
        }
        self.take_workload_error()?;
        Ok(())
    }

    #[inline]
    pub(super) fn enabled(&self) -> bool {
        self.active.is_some() || self.workload.is_some()
    }

    pub(super) fn workload_enabled(&self) -> bool {
        self.workload.is_some()
    }

    fn workload_record(&mut self, payload: WorkloadRecordPayload) {
        if self.workload_error.is_some() {
            return;
        }
        let result = self
            .workload
            .as_mut()
            .map(|workload| workload.sink.record(payload));
        if let Some(Err(error)) = result {
            self.workload_error = Some(error.to_string());
        }
    }

    fn workload_event(&mut self, kind: WorkloadEventKind) {
        if self.workload_error.is_some() {
            return;
        }
        let elapsed_ns = duration_ns(self.started_at.elapsed());
        let Some(workload) = self.workload.as_mut() else {
            return;
        };
        let event_sequence = workload.next_event_sequence;
        workload.next_event_sequence = workload.next_event_sequence.saturating_add(1);
        if let Err(error) = workload.sink.record_event(WorkloadEvent {
            event_sequence,
            elapsed_ns,
            kind,
        }) {
            self.workload_error = Some(error.to_string());
        }
    }

    fn workload_sanitization_delta(&mut self, delta: crate::task_pool::SanitizationDelta) {
        for volume in delta.volumes {
            self.workload_record(WorkloadRecordPayload::Volume(volume));
        }
        for path in delta.paths {
            self.workload_record(WorkloadRecordPayload::Path(path));
        }
    }

    fn take_workload_error(&mut self) -> Result<()> {
        match self.workload_error.take() {
            Some(detail) => Err(Error::Message {
                context: "Workload trace recorder error: ",
                detail,
            }),
            None => Ok(()),
        }
    }

    fn current_work_unit(&self, node_id: NodeId) -> Option<WorkUnitIdentity> {
        self.workload
            .as_ref()
            .and_then(|workload| workload.work_units.get(&node_id.index()).cloned())
    }

    pub(super) fn capture_graph_range(
        &mut self,
        graph: &TaskGraph,
        start: usize,
        end: usize,
        ready: &[ReadyTask],
        expansion_parent: Option<NodeId>,
    ) {
        if !self.workload_enabled() || start >= end {
            return;
        }
        let parent_work_unit = expansion_parent.and_then(|id| self.current_work_unit(id));
        let run_id = self.workload.as_ref().expect("workload enabled").run_id;
        let mut new_nodes = Vec::with_capacity(end - start);
        for index in start..end {
            let Some(id) = NodeId::new(index).ok() else {
                continue;
            };
            let task = graph.trace_task(id).or_else(|| {
                ready
                    .iter()
                    .find(|candidate| candidate.id == id)
                    .map(|candidate| &candidate.task)
            });
            let Some(task) = task else {
                self.workload_error = Some(format!(
                    "capture could not resolve task payload for graph node {index}"
                ));
                return;
            };
            let Some(dag_hint) = graph.trace_dag_hint(id) else {
                self.workload_error = Some(format!(
                    "capture could not resolve DagHint for graph node {index}"
                ));
                return;
            };
            let node_id = WorkloadNodeId {
                run_id,
                node_id: index,
            };
            if let Some(workload) = self.workload.as_mut() {
                if let Err(error) = workload.sink.record_node(WorkloadNode {
                    id: node_id.clone(),
                    task_kind: task_kind(task).to_owned(),
                    dag_hint: workload_dag_hint(dag_hint),
                    expansion_parent: parent_work_unit.clone(),
                }) {
                    self.workload_error = Some(error.to_string());
                    return;
                }
            }
            self.workload_event(WorkloadEventKind::Created {
                node: node_id.clone(),
            });
            new_nodes.push(node_id);
        }
        let new_edges = graph
            .trace_edges_touching_range(start, end)
            .into_iter()
            .map(|(from, to)| WorkloadEdge {
                from: WorkloadNodeId {
                    run_id,
                    node_id: from.index(),
                },
                to: WorkloadNodeId {
                    run_id,
                    node_id: to.index(),
                },
            })
            .collect::<Vec<_>>();
        for edge in &new_edges {
            if let Some(workload) = self.workload.as_mut() {
                if let Err(error) = workload.sink.record_edge(edge.clone()) {
                    self.workload_error = Some(error.to_string());
                    return;
                }
            }
        }
        if let Some(parent) = parent_work_unit {
            self.workload_event(WorkloadEventKind::Expanded {
                parent,
                new_nodes,
                new_edges,
            });
        }
    }

    pub(super) fn record(&mut self, kind: SchedulerTraceEventKind) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let elapsed_ns = u64::try_from(active.started_at.elapsed().as_nanos()).unwrap_or(u64::MAX);
        active
            .trace
            .events
            .push(SchedulerTraceEvent { elapsed_ns, kind });
    }

    pub(super) fn created_range(&mut self, start: usize, end: usize) {
        if self.active.is_none() {
            return;
        }
        for node_id in start..end {
            self.record(SchedulerTraceEventKind::Created { node_id });
        }
    }

    pub(super) fn ready_tasks(&mut self, ready: &[ReadyTask]) {
        if !self.enabled() {
            return;
        }
        for ready in ready {
            self.record(SchedulerTraceEventKind::Ready {
                node_id: ready.id.index(),
                task_kind: task_kind(&ready.task).to_owned(),
                continuation: ready.dag_hint.uses_continuation_lane(),
            });
            let work_unit = self.workload.as_mut().map(|workload| {
                let generation = match workload.generations.get_mut(&ready.id.index()) {
                    Some(generation) => {
                        *generation = generation.saturating_add(1);
                        *generation
                    }
                    None => {
                        workload.generations.insert(ready.id.index(), 0);
                        0
                    }
                };
                let identity = WorkUnitIdentity {
                    node: WorkloadNodeId {
                        run_id: workload.run_id,
                        node_id: ready.id.index(),
                    },
                    task_kind: task_kind(&ready.task).to_owned(),
                    phase: work_unit_phase(&ready.task),
                    attempt: 1,
                    continuation_generation: generation,
                };
                workload
                    .work_units
                    .insert(ready.id.index(), identity.clone());
                identity
            });
            if let Some(work_unit) = work_unit {
                self.workload_event(WorkloadEventKind::Ready {
                    work_unit,
                    dag_hint: workload_dag_hint(ready.dag_hint),
                    batch_class: super::super::verify::is_md5_verify_task(&ready.task)
                        .then_some(crate::task_pool::WorkloadBatchClass::Md5Verify),
                });
            }
        }
    }

    pub(super) fn routed(
        &mut self,
        node_id: NodeId,
        priority: TaskPriority,
        resources: &ResourceRequest,
    ) {
        if !self.enabled() {
            return;
        }
        let demand = SchedulerResourceDemand {
            cpu_on_async: resources.cpu_on_async,
            hdiff_decoder_start: resources.hdiff_decoder_start,
            run_class: resources.run.into(),
            network_class: resources.network.map(Into::into),
            read_volumes: resources.read_volumes.clone(),
            write_volumes: resources.write_volumes.clone(),
            metadata_volumes: resources.metadata_volumes.clone(),
            archive_save_volumes: resources.archive_save_volumes.clone(),
            archive_commit_volumes: resources.archive_commit_volumes.clone(),
            extract: resources.extract,
            mutation_paths: resources.mutation_paths.clone(),
            storage_reservations: resources
                .storage_reservations
                .iter()
                .map(|reservation| StorageReservationDemand {
                    volume: reservation.volume.clone(),
                    bytes: reservation.bytes,
                })
                .collect(),
            reuse_probe: resources.reuse_probe,
            reuse_commit: resources.reuse_commit,
            priority_cost: resources.priority_cost,
            service_estimate: resources.service_estimate,
        };
        if let Some(workload) = self.workload.as_mut() {
            workload
                .service_estimates
                .insert(node_id.index(), resources.service_estimate);
        }
        let sanitized = self
            .workload
            .as_mut()
            .map(|workload| workload.sanitizer.sanitize_demand(&demand));
        if let Some((demand, delta)) = sanitized {
            self.workload_sanitization_delta(delta);
            if let Some(work_unit) = self.current_work_unit(node_id) {
                self.workload_event(WorkloadEventKind::Routed {
                    work_unit,
                    priority: priority.into(),
                    demand,
                });
            }
        }
        self.record(SchedulerTraceEventKind::Routed {
            node_id: node_id.index(),
            priority: priority.into(),
            demand,
        });
    }

    pub(super) fn admitted(
        &mut self,
        node_id: NodeId,
        service_estimate: ServiceEstimate,
        occupancy: ResourceOccupancy,
    ) {
        if let Some(work_unit) = self.current_work_unit(node_id) {
            self.workload_event(WorkloadEventKind::Admitted {
                work_unit: work_unit.clone(),
                service_estimate,
            });
            let sanitized = self
                .workload
                .as_mut()
                .map(|workload| workload.sanitizer.sanitize_occupancy(&occupancy));
            if let Some((occupancy, delta)) = sanitized {
                self.workload_sanitization_delta(delta);
                self.workload_event(WorkloadEventKind::Occupancy {
                    action: WorkloadOccupancyAction::Acquire,
                    work_unit,
                    occupancy,
                });
            }
        }
        self.record(SchedulerTraceEventKind::Admitted {
            node_id: node_id.index(),
            service_estimate,
        });
        self.record(SchedulerTraceEventKind::Occupancy {
            action: ResourceOccupancyAction::Acquire,
            node_id: node_id.index(),
            occupancy,
        });
    }

    pub(super) fn released(&mut self, node_id: NodeId, occupancy: ResourceOccupancy) {
        if let Some(work_unit) = self.current_work_unit(node_id) {
            let sanitized = self
                .workload
                .as_mut()
                .map(|workload| workload.sanitizer.sanitize_occupancy(&occupancy));
            if let Some((occupancy, delta)) = sanitized {
                self.workload_sanitization_delta(delta);
                self.workload_event(WorkloadEventKind::Occupancy {
                    action: WorkloadOccupancyAction::Release,
                    work_unit,
                    occupancy,
                });
            }
        }
        self.record(SchedulerTraceEventKind::Occupancy {
            action: ResourceOccupancyAction::Release,
            node_id: node_id.index(),
            occupancy,
        });
    }

    pub(super) fn started(&mut self, node_id: NodeId) {
        if let Some(work_unit) = self.current_work_unit(node_id) {
            self.workload_event(WorkloadEventKind::Started { work_unit });
        }
        self.record(SchedulerTraceEventKind::Started {
            node_id: node_id.index(),
        });
    }

    pub(super) fn finished(
        &mut self,
        node_id: NodeId,
        run: &TaskRun,
        queue_wait: Duration,
        run_time: Duration,
        observed_storage_read_bytes: Option<u64>,
    ) {
        if let Some(work_unit) = self.current_work_unit(node_id) {
            let estimate = self
                .workload
                .as_ref()
                .and_then(|workload| workload.service_estimates.get(&node_id.index()).copied())
                .unwrap_or_default();
            let mut observed_service =
                crate::task_pool::ObservedService::from_estimate(duration_ns(run_time), estimate);
            if let Some(storage_read_bytes) = observed_storage_read_bytes {
                observed_service.storage_read_bytes =
                    crate::task_pool::ServiceQuantity::observed(storage_read_bytes);
            }
            #[cfg(feature = "hdiff-patch")]
            let hdiff_retention_released = work_unit.phase == WorkUnitPhase::HdiffDecode
                && !matches!(
                    run,
                    TaskRun::Continue(Task::DecodeHdiffPatchEntry {
                        retained: Some(_),
                        ..
                    })
                );
            #[cfg(not(feature = "hdiff-patch"))]
            let hdiff_retention_released = false;
            self.workload_event(WorkloadEventKind::Finished {
                work_unit,
                completion: workload_completion(run),
                hdiff_retention_released,
                queue_wait_ns: duration_ns(queue_wait),
                observed_service,
            });
        }
        self.record(SchedulerTraceEventKind::Finished {
            node_id: node_id.index(),
            completion: completion(run),
            queue_wait_ns: duration_ns(queue_wait),
            run_time_ns: duration_ns(run_time),
        });
    }

    pub(super) fn considered(
        &mut self,
        node_id: NodeId,
        priority: TaskPriority,
        candidate_index: usize,
        run_class: RunClass,
        network_class: Option<NetworkClass>,
        batch_member: bool,
        blocked_by: Vec<AdmissionBlockReason>,
    ) {
        let sanitized = self
            .workload
            .as_mut()
            .map(|workload| workload.sanitizer.sanitize_block_reasons(&blocked_by));
        if let Some((blocked_by_sanitized, delta)) = sanitized {
            self.workload_sanitization_delta(delta);
            if let Some(work_unit) = self.current_work_unit(node_id) {
                self.workload_event(WorkloadEventKind::Considered {
                    work_unit,
                    priority: priority.into(),
                    candidate_index,
                    run_class: run_class.into(),
                    network_class: network_class.map(Into::into),
                    batch_member,
                    blocked_by: blocked_by_sanitized,
                });
            }
        }
        self.record(SchedulerTraceEventKind::Considered {
            node_id: node_id.index(),
            priority: priority.into(),
            candidate_index,
            run_class: run_class.into(),
            network_class: network_class.map(Into::into),
            batch_member,
            blocked_by,
        });
    }

    pub(super) fn decision(
        &mut self,
        ready_frontier_len: usize,
        ready_backlog_len: usize,
        priority: TaskPriority,
        candidate_index: usize,
        run_class: RunClass,
        network_class: Option<NetworkClass>,
        batch_member: bool,
    ) {
        let decision = WorkloadDecision {
            ready_frontier_len,
            ready_backlog_len,
            priority: priority.into(),
            candidate_index,
            lookahead_exhausted: !batch_member && candidate_index >= PRIORITY_LOOKAHEAD,
            run_class: run_class.into(),
            network_class: network_class.map(Into::into),
            batch_member,
        };
        self.workload_event(WorkloadEventKind::Decision(decision.clone()));
        self.record(SchedulerTraceEventKind::Decision(SchedulerDecision {
            ready_frontier_len,
            ready_backlog_len,
            priority: priority.into(),
            candidate_index,
            lookahead_exhausted: decision.lookahead_exhausted,
            run_class: run_class.into(),
            network_class: network_class.map(Into::into),
            batch_member,
        }));
    }

    pub(super) fn finish(mut self) -> Result<Option<SchedulerTrace>> {
        self.take_workload_error()?;
        if let Some(workload) = self.workload.take() {
            let TraceSinkFinish {
                footer,
                footer_written,
                ..
            } = workload.sink.finish()?;
            if footer.writer_error.is_some() || !footer_written {
                return Err(Error::Message {
                    context: "Workload trace recorder error: ",
                    detail: footer
                        .writer_error
                        .unwrap_or_else(|| "trace footer was not durably written".to_owned()),
                });
            }
        }
        self.take_workload_error()?;
        Ok(self.active.map(|active| active.trace))
    }
}

pub(super) fn unique_capture_path(base: &std::path::Path, run_id: u64) -> std::path::PathBuf {
    if !base.exists() {
        return base.to_path_buf();
    }
    let parent = base.parent().unwrap_or_else(|| std::path::Path::new(""));
    let stem = base
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("workload");
    let extension = base.extension().and_then(|value| value.to_str());
    let file_name = match extension {
        Some(extension) => format!("{stem}.run-{run_id}.{extension}"),
        None => format!("{stem}.run-{run_id}"),
    };
    parent.join(file_name)
}

fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn completion(run: &TaskRun) -> SchedulerCompletion {
    match run {
        TaskRun::Succeeded => SchedulerCompletion::Succeeded,
        TaskRun::Failed { .. } => SchedulerCompletion::Failed,
        TaskRun::Cancelled => SchedulerCompletion::Cancelled,
        TaskRun::Continue(_) => SchedulerCompletion::Continued,
        TaskRun::Expand(_) => SchedulerCompletion::Expanded,
        TaskRun::ExpandThen { .. } => SchedulerCompletion::ExpandedThen,
    }
}

fn workload_completion(run: &TaskRun) -> WorkloadCompletion {
    match run {
        TaskRun::Succeeded => WorkloadCompletion::Succeeded,
        TaskRun::Failed { .. } => WorkloadCompletion::Failed,
        TaskRun::Cancelled => WorkloadCompletion::Cancelled,
        TaskRun::Continue(_) => WorkloadCompletion::Continued,
        TaskRun::Expand(_) => WorkloadCompletion::Expanded,
        TaskRun::ExpandThen { .. } => WorkloadCompletion::ExpandedThen,
    }
}

fn workload_dag_hint(hint: DagHint) -> WorkloadDagHint {
    WorkloadDagHint {
        origin: match hint.origin {
            TaskOrigin::Root => WorkloadTaskOrigin::Root,
            TaskOrigin::StaticDependency => WorkloadTaskOrigin::StaticDependency,
            TaskOrigin::DynamicExpansion => WorkloadTaskOrigin::DynamicExpansion,
            TaskOrigin::Continuation => WorkloadTaskOrigin::Continuation,
        },
        depth: hint.depth,
        local_rank: hint.local_rank.map(|rank| rank.get()),
    }
}

fn work_unit_phase(task: &Task) -> WorkUnitPhase {
    match task {
        Task::ApplyPatchEntry { patch, entry_index }
            if patch.entry(*entry_index).is_some_and(|entry| {
                matches!(entry.source, crate::PlannedPatchSource::Hdiff { .. })
            }) =>
        {
            WorkUnitPhase::HdiffPrepare
        }
        Task::DecodeHdiffPatchEntry { .. } => WorkUnitPhase::HdiffDecode,
        Task::CommitHdiffPatchEntry { .. } => WorkUnitPhase::HdiffCommit,
        _ => WorkUnitPhase::Generic,
    }
}

fn task_kind(task: &Task) -> &'static str {
    match task {
        Task::OpenArchive { .. } => "OpenArchive",
        Task::Download { .. } => "Download",
        Task::Verify { .. } => "Verify",
        Task::VerifyMetadata { .. } => "VerifyMetadata",
        Task::RepairFile { .. } => "RepairFile",
        Task::VerifyReuseVolume { .. } => "VerifyReuseVolume",
        Task::ReuseFile { .. } => "ReuseFile",
        Task::FetchArchiveRepairFile { .. } => "FetchArchiveRepairFile",
        Task::ExtractArchiveRepairFile { .. } => "ExtractArchiveRepairFile",
        Task::FetchArchiveRange { .. } => "FetchArchiveRange",
        Task::DiscoverArchiveDirectory { .. } => "DiscoverArchiveDirectory",
        Task::InspectArchiveIndex { .. } => "InspectArchiveIndex",
        Task::ReadArchiveControls { .. } => "ReadArchiveControls",
        Task::ProbePatchArtifact { .. } => "ProbePatchArtifact",
        Task::MeasurePatchRelocation { .. } => "MeasurePatchRelocation",
        Task::SavePatchPlan { .. } => "SavePatchPlan",
        Task::ExtractArchiveShard { .. } => "ExtractArchiveShard",
        Task::RetainArchiveVolume { .. } => "RetainArchiveVolume",
        Task::FinishArchive { .. } => "FinishArchive",
        Task::PreparePatchApply { .. } => "PreparePatchApply",
        Task::ApplyPatchEntry { .. } => "ApplyPatchEntry",
        Task::DecodeHdiffPatchEntry { .. } => "DecodeHdiffPatchEntry",
        Task::CommitHdiffPatchEntry { .. } => "CommitHdiffPatchEntry",
        Task::ReleasePatchBase { .. } => "ReleasePatchBase",
        Task::ApplyPatchDeletes { .. } => "ApplyPatchDeletes",
        Task::CommitPatchDeferred { .. } => "CommitPatchDeferred",
        Task::CleanPatchApply { .. } => "CleanPatchApply",
        Task::CleanupArchive { .. } => "CleanupArchive",
        Task::ApplyExtractedVfsPatchManifest { .. } => "ApplyExtractedVfsPatchManifest",
        Task::ApplyDeleteManifest { .. } => "ApplyDeleteManifest",
    }
}

impl From<RunClass> for SchedulerRunClass {
    fn from(value: RunClass) -> Self {
        match value {
            RunClass::AsyncIo => Self::AsyncIo,
            RunClass::Cpu => Self::Cpu,
            RunClass::Blocking => Self::Blocking,
        }
    }
}

impl From<NetworkClass> for SchedulerNetworkClass {
    fn from(value: NetworkClass) -> Self {
        match value {
            NetworkClass::General => Self::General,
            NetworkClass::Vfs => Self::Vfs,
            NetworkClass::Archive => Self::Archive,
            NetworkClass::ArchiveBackground => Self::ArchiveBackground,
        }
    }
}

impl From<TaskPriority> for SchedulerTaskPriority {
    fn from(value: TaskPriority) -> Self {
        match value {
            TaskPriority::Continuation => Self::Continuation,
            TaskPriority::Bulk => Self::Bulk,
        }
    }
}
