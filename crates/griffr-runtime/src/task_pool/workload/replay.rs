use super::retention::DecoderRetention;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque};

use serde::{Deserialize, Serialize};

use super::{
    CompactExpansion, CompactNode, CompactWorkUnit, CompactWorkload, WorkUnitIdentity,
    WorkUnitPhase, WorkloadAdmissionBlockReason, WorkloadBatchClass, WorkloadCompletion,
    WorkloadNodeId, WorkloadResourceDemand, WorkloadVolumePolicy, WorkloadVolumeStreamingMode,
};
use crate::error::{Error, Result};
use crate::task_pool::{SchedulerNetworkClass, SchedulerRunClass, SchedulerTaskPriority};

const RUN_SCHEDULE: [SchedulerRunClass; 4] = [
    SchedulerRunClass::AsyncIo,
    SchedulerRunClass::Cpu,
    SchedulerRunClass::Blocking,
    SchedulerRunClass::AsyncIo,
];
const NETWORK_SCHEDULE: [SchedulerNetworkClass; 8] = [
    SchedulerNetworkClass::General,
    SchedulerNetworkClass::General,
    SchedulerNetworkClass::General,
    SchedulerNetworkClass::General,
    SchedulerNetworkClass::Archive,
    SchedulerNetworkClass::Archive,
    SchedulerNetworkClass::Vfs,
    SchedulerNetworkClass::ArchiveBackground,
];
const AGE_BUCKET_NS: u64 = 5_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayPolicy {
    CurrentProduction,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayResourceUtilization {
    pub cpu_basis_points: u64,
    pub blocking_basis_points: u64,
    pub network_basis_points: u64,
    pub extract_basis_points: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayQueueSummary {
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    pub max_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaySummary {
    pub policy: ReplayPolicy,
    pub makespan_ns: u64,
    pub longest_chain_service_ns: u64,
    pub queue_wait: ReplayQueueSummary,
    pub resource_utilization: ReplayResourceUtilization,
    pub candidate_index_histogram: BTreeMap<usize, u64>,
    pub lookahead_exhaustion_count: u64,
    pub admission_block_breakdown: BTreeMap<String, u64>,
    pub max_concurrently_running_work: usize,
    pub completed_work_units: usize,
    /// Stable non-cryptographic fingerprint over the deterministic summary fields.
    pub determinism_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayResult {
    pub summary: ReplaySummary,
    pub completion_times_ns: BTreeMap<WorkUnitIdentity, u64>,
}

#[derive(Debug)]
struct ReplayGraph {
    deps: Vec<Vec<usize>>,
    dependents: Vec<Vec<usize>>,
}

impl ReplayGraph {
    fn build(workload: &CompactWorkload) -> Result<Self> {
        let unit_index = workload
            .work_units
            .iter()
            .enumerate()
            .map(|(index, unit)| (unit.identity.clone(), index))
            .collect::<BTreeMap<_, _>>();
        let units_by_node = units_by_node(workload);
        let nodes = workload
            .nodes
            .iter()
            .map(|node| (node.node.id.clone(), node))
            .collect::<BTreeMap<_, _>>();
        let expansions = workload
            .expansions
            .iter()
            .map(|expansion| (expansion.parent.clone(), expansion))
            .collect::<BTreeMap<_, _>>();
        let mut barrier_cache = BTreeMap::<WorkloadNodeId, Vec<usize>>::new();
        let mut visiting = BTreeSet::new();
        let mut deps = vec![Vec::new(); workload.work_units.len()];

        for (node_id, unit_indices) in &units_by_node {
            let node = nodes.get(node_id).ok_or_else(|| {
                replay_error(format!(
                    "work units reference node {node_id:?} absent from compact topology"
                ))
            })?;
            let mut retention = DecoderRetention::default();
            for (position, &index) in unit_indices.iter().enumerate() {
                let unit = &workload.work_units[index];
                if usize::try_from(unit.identity.continuation_generation).ok() != Some(position) {
                    return Err(replay_error(format!(
                        "invalid continuation generation for {:?}",
                        unit.identity
                    )));
                }
                retention
                    .admit(unit.identity.phase, unit.demand.hdiff_decoder_start)
                    .and_then(|()| {
                        retention.finish(
                            unit.identity.phase,
                            unit.completion,
                            unit.hdiff_retention_released,
                        )
                    })
                    .map_err(|reason| replay_error(format!("{reason} for {:?}", unit.identity)))?;
            }
            if retention.is_held() {
                return Err(replay_error(format!(
                    "dangling decoder retention for {node_id:?}"
                )));
            }
            for (position, &unit_idx) in unit_indices.iter().enumerate() {
                let mut required = BTreeSet::new();
                if position == 0 {
                    if let Some(parent) = &node.node.expansion_parent {
                        required.insert(*unit_index.get(parent).ok_or_else(|| {
                            replay_error(format!(
                                "dynamic node {node_id:?} references missing expansion parent {parent:?}"
                            ))
                        })?);
                    }
                    for dependency in &node.dependencies {
                        for barrier in node_completion_barrier(
                            dependency,
                            workload,
                            &units_by_node,
                            &nodes,
                            &expansions,
                            &unit_index,
                            &mut barrier_cache,
                            &mut visiting,
                        )? {
                            required.insert(barrier);
                        }
                    }
                } else {
                    let previous = unit_indices[position - 1];
                    let previous_unit = &workload.work_units[previous];
                    if matches!(
                        previous_unit.completion,
                        WorkloadCompletion::Expanded | WorkloadCompletion::ExpandedThen
                    ) {
                        if let Some(expansion) = expansions.get(&previous_unit.identity) {
                            let terminals = expansion_terminal_nodes(expansion);
                            if terminals.is_empty() {
                                required.insert(previous);
                            } else {
                                for terminal in terminals {
                                    for barrier in node_completion_barrier(
                                        &terminal,
                                        workload,
                                        &units_by_node,
                                        &nodes,
                                        &expansions,
                                        &unit_index,
                                        &mut barrier_cache,
                                        &mut visiting,
                                    )? {
                                        required.insert(barrier);
                                    }
                                }
                            }
                        } else {
                            required.insert(previous);
                        }
                    } else {
                        required.insert(previous);
                    }
                }
                deps[unit_idx] = required.into_iter().collect();
            }
        }

        let mut dependents = vec![Vec::new(); deps.len()];
        for (unit, dependencies) in deps.iter().enumerate() {
            for &dependency in dependencies {
                if dependency == unit {
                    return Err(replay_error(format!(
                        "work unit {} has a replay self-dependency",
                        unit
                    )));
                }
                dependents[dependency].push(unit);
            }
        }
        for dependents in &mut dependents {
            dependents.sort_unstable();
            dependents.dedup();
        }
        Ok(Self { deps, dependents })
    }
}

#[allow(clippy::too_many_arguments)]
fn node_completion_barrier(
    node_id: &WorkloadNodeId,
    workload: &CompactWorkload,
    units_by_node: &BTreeMap<WorkloadNodeId, Vec<usize>>,
    nodes: &BTreeMap<WorkloadNodeId, &CompactNode>,
    expansions: &BTreeMap<WorkUnitIdentity, &CompactExpansion>,
    unit_index: &BTreeMap<WorkUnitIdentity, usize>,
    cache: &mut BTreeMap<WorkloadNodeId, Vec<usize>>,
    visiting: &mut BTreeSet<WorkloadNodeId>,
) -> Result<Vec<usize>> {
    if let Some(cached) = cache.get(node_id) {
        return Ok(cached.clone());
    }
    if !visiting.insert(node_id.clone()) {
        return Err(replay_error(format!(
            "cycle detected while resolving completion barrier for {node_id:?}"
        )));
    }
    let _node = nodes
        .get(node_id)
        .ok_or_else(|| replay_error(format!("missing compact node {node_id:?}")))?;
    let unit_indices = units_by_node.get(node_id).ok_or_else(|| {
        replay_error(format!(
            "node {node_id:?} has no captured WorkUnit and cannot satisfy a dependency"
        ))
    })?;
    let &last = unit_indices
        .last()
        .ok_or_else(|| replay_error(format!("node {node_id:?} has no WorkUnit")))?;
    let last_unit = &workload.work_units[last];
    let barriers = if matches!(
        last_unit.completion,
        WorkloadCompletion::Expanded | WorkloadCompletion::ExpandedThen
    ) {
        if let Some(expansion) = expansions.get(&last_unit.identity) {
            let terminals = expansion_terminal_nodes(expansion);
            if terminals.is_empty() {
                vec![last]
            } else {
                let mut resolved = BTreeSet::new();
                for terminal in terminals {
                    for barrier in node_completion_barrier(
                        &terminal,
                        workload,
                        units_by_node,
                        nodes,
                        expansions,
                        unit_index,
                        cache,
                        visiting,
                    )? {
                        resolved.insert(barrier);
                    }
                }
                resolved.into_iter().collect()
            }
        } else {
            vec![last]
        }
    } else {
        vec![*unit_index.get(&last_unit.identity).unwrap_or(&last)]
    };
    visiting.remove(node_id);
    cache.insert(node_id.clone(), barriers.clone());
    Ok(barriers)
}

fn expansion_terminal_nodes(expansion: &CompactExpansion) -> Vec<WorkloadNodeId> {
    let members = expansion
        .new_nodes
        .iter()
        .cloned()
        .collect::<BTreeSet<WorkloadNodeId>>();
    let has_local_dependent = expansion
        .new_edges
        .iter()
        .filter(|edge| members.contains(&edge.from) && members.contains(&edge.to))
        .map(|edge| edge.from.clone())
        .collect::<BTreeSet<_>>();
    expansion
        .new_nodes
        .iter()
        .filter(|node| !has_local_dependent.contains(*node))
        .cloned()
        .collect()
}

fn units_by_node(workload: &CompactWorkload) -> BTreeMap<WorkloadNodeId, Vec<usize>> {
    let mut map = BTreeMap::<WorkloadNodeId, Vec<usize>>::new();
    for (index, unit) in workload.work_units.iter().enumerate() {
        map.entry(unit.identity.node.clone())
            .or_default()
            .push(index);
    }
    map
}

#[derive(Debug, Default)]
struct ReplayBacklog {
    continuation: [VecDeque<usize>; 3],
    bulk: [VecDeque<usize>; 3],
    continuation_cursor: usize,
    bulk_cursor: usize,
    len: usize,
}

impl ReplayBacklog {
    fn push(&mut self, unit: usize, work: &CompactWorkUnit) {
        let class = run_index(work.demand.run_class);
        match work.priority {
            SchedulerTaskPriority::Continuation => self.continuation[class].push_back(unit),
            SchedulerTaskPriority::Bulk => self.bulk[class].push_back(unit),
        }
        self.len = self.len.saturating_add(1);
    }

    fn pop(&mut self) -> Option<usize> {
        let unit = pop_ready_class(&mut self.continuation, &mut self.continuation_cursor)
            .or_else(|| pop_ready_class(&mut self.bulk, &mut self.bulk_cursor));
        if unit.is_some() {
            self.len = self.len.saturating_sub(1);
        }
        unit
    }
}

fn pop_ready_class(queues: &mut [VecDeque<usize>; 3], cursor: &mut usize) -> Option<usize> {
    for offset in 0..queues.len() {
        let index = (*cursor + offset) % queues.len();
        if let Some(unit) = queues[index].pop_front() {
            *cursor = (index + 1) % queues.len();
            return Some(unit);
        }
    }
    None
}

#[derive(Debug, Default)]
struct ReplayLane {
    units: VecDeque<usize>,
    volume_depth: BTreeMap<String, usize>,
    run_counts: [usize; 3],
    network_counts: [usize; 4],
}

impl ReplayLane {
    fn push(&mut self, unit: usize, work: &CompactWorkUnit) {
        self.units.push_back(unit);
        self.run_counts[run_index(work.demand.run_class)] =
            self.run_counts[run_index(work.demand.run_class)].saturating_add(1);
        if let Some(network) = work.demand.network_class {
            self.network_counts[network_index(network)] =
                self.network_counts[network_index(network)].saturating_add(1);
        }
        for volume in work
            .demand
            .read_volumes
            .iter()
            .chain(&work.demand.write_volumes)
            .chain(&work.demand.metadata_volumes)
        {
            *self.volume_depth.entry(volume.clone()).or_default() += 1;
        }
    }

    fn remove(&mut self, index: usize, workload: &CompactWorkload) -> Option<usize> {
        let unit = self.units.remove(index)?;
        let work = &workload.work_units[unit];
        let run = run_index(work.demand.run_class);
        self.run_counts[run] = self.run_counts[run].saturating_sub(1);
        if let Some(network) = work.demand.network_class {
            let network = network_index(network);
            self.network_counts[network] = self.network_counts[network].saturating_sub(1);
        }
        for volume in work
            .demand
            .read_volumes
            .iter()
            .chain(&work.demand.write_volumes)
            .chain(&work.demand.metadata_volumes)
        {
            decrement(&mut self.volume_depth, volume);
        }
        Some(unit)
    }

    fn has_network(&self, network: SchedulerNetworkClass) -> bool {
        self.network_counts[network_index(network)] > 0
    }
}

#[derive(Debug, Default)]
struct ReplayQueue {
    continuation: ReplayLane,
    bulk: ReplayLane,
    continuation_streak: [usize; 3],
    run_cursor: usize,
    network_cursor: usize,
    queued_reuse_commits: usize,
    queued_write_units: BTreeSet<usize>,
}

impl ReplayQueue {
    fn len(&self) -> usize {
        self.continuation
            .units
            .len()
            .saturating_add(self.bulk.units.len())
    }

    fn push(&mut self, unit: usize, work: &CompactWorkUnit) {
        if work.demand.reuse_commit {
            self.queued_reuse_commits = self.queued_reuse_commits.saturating_add(1);
        }
        if !work.demand.write_volumes.is_empty() {
            self.queued_write_units.insert(unit);
        }
        match work.priority {
            SchedulerTaskPriority::Continuation => self.continuation.push(unit, work),
            SchedulerTaskPriority::Bulk => self.bulk.push(unit, work),
        }
    }

    fn remove(
        &mut self,
        priority: SchedulerTaskPriority,
        index: usize,
        workload: &CompactWorkload,
    ) -> Option<usize> {
        let unit = match priority {
            SchedulerTaskPriority::Continuation => self.continuation.remove(index, workload),
            SchedulerTaskPriority::Bulk => self.bulk.remove(index, workload),
        }?;
        let work = &workload.work_units[unit];
        if work.demand.reuse_commit {
            self.queued_reuse_commits = self.queued_reuse_commits.saturating_sub(1);
        }
        self.queued_write_units.remove(&unit);
        Some(unit)
    }
}

#[derive(Debug, Clone, Default)]
struct ResourceState {
    cpu: usize,
    hdiff_decoders: BTreeSet<WorkloadNodeId>,
    blocking: usize,
    network: usize,
    extract: usize,
    reuse_commits: usize,
    reads: BTreeMap<String, usize>,
    writes: BTreeMap<String, usize>,
    metadata: BTreeMap<String, usize>,
    archive_savers: BTreeMap<String, usize>,
    archive_commits: BTreeMap<String, usize>,
    mutations: BTreeMap<String, usize>,
}

impl ResourceState {
    fn acquire(&mut self, demand: &WorkloadResourceDemand) {
        if demand.run_class == SchedulerRunClass::Cpu || demand.cpu_on_async {
            self.cpu = self.cpu.saturating_add(1);
        }
        if demand.run_class == SchedulerRunClass::Blocking {
            self.blocking = self.blocking.saturating_add(1);
        }
        if demand.network_class.is_some() {
            self.network = self.network.saturating_add(1);
        }
        if demand.extract {
            self.extract = self.extract.saturating_add(1);
        }
        if demand.reuse_commit {
            self.reuse_commits = self.reuse_commits.saturating_add(1);
        }
        increment_all(&mut self.reads, &demand.read_volumes);
        increment_all(&mut self.writes, &demand.write_volumes);
        increment_all(&mut self.metadata, &demand.metadata_volumes);
        increment_all(&mut self.archive_savers, &demand.archive_save_volumes);
        for (volume, _) in &demand.archive_commit_volumes {
            increment(&mut self.archive_commits, volume);
        }
        increment_all(&mut self.mutations, &demand.mutation_paths);
    }

    fn release(&mut self, demand: &WorkloadResourceDemand) {
        if demand.run_class == SchedulerRunClass::Cpu || demand.cpu_on_async {
            self.cpu = self.cpu.saturating_sub(1);
        }
        if demand.run_class == SchedulerRunClass::Blocking {
            self.blocking = self.blocking.saturating_sub(1);
        }
        if demand.network_class.is_some() {
            self.network = self.network.saturating_sub(1);
        }
        if demand.extract {
            self.extract = self.extract.saturating_sub(1);
        }
        if demand.reuse_commit {
            self.reuse_commits = self.reuse_commits.saturating_sub(1);
        }
        decrement_all(&mut self.reads, &demand.read_volumes);
        decrement_all(&mut self.writes, &demand.write_volumes);
        decrement_all(&mut self.metadata, &demand.metadata_volumes);
        decrement_all(&mut self.archive_savers, &demand.archive_save_volumes);
        for (volume, _) in &demand.archive_commit_volumes {
            decrement(&mut self.archive_commits, volume);
        }
        decrement_all(&mut self.mutations, &demand.mutation_paths);
    }

    fn blockers(
        &self,
        demand: &WorkloadResourceDemand,
        workload: &CompactWorkload,
        queued_reuse_commits: usize,
        reserved_write_volumes: &BTreeSet<String>,
        path_parents: &BTreeMap<String, Option<String>>,
    ) -> Vec<WorkloadAdmissionBlockReason> {
        let config = &workload.scheduler;
        let mut reasons = Vec::new();
        if demand.hdiff_decoder_start && self.hdiff_decoders.len() >= config.hdiff_decoder_slots {
            reasons.push(WorkloadAdmissionBlockReason::HdiffDecoderMemory);
        }
        if (demand.run_class == SchedulerRunClass::Cpu || demand.cpu_on_async)
            && self.cpu >= config.cpu_slots
        {
            reasons.push(WorkloadAdmissionBlockReason::Cpu);
        }
        if demand.run_class == SchedulerRunClass::Blocking && self.blocking >= config.blocking_slots
        {
            reasons.push(WorkloadAdmissionBlockReason::Blocking);
        }
        if demand.network_class.is_some() && self.network >= config.network_slots {
            reasons.push(WorkloadAdmissionBlockReason::Network);
        }
        if demand.extract && self.extract >= config.extract_slots {
            reasons.push(WorkloadAdmissionBlockReason::Extract);
        }
        if demand.reuse_probe
            && self.reuse_commits.saturating_add(queued_reuse_commits)
                >= config.reuse_queue_limit.max(1)
        {
            reasons.push(WorkloadAdmissionBlockReason::ReuseQueue);
        }
        for volume in &demand.archive_save_volumes {
            if self.archive_savers.get(volume).copied().unwrap_or(0) > 0 {
                reasons.push(WorkloadAdmissionBlockReason::ArchiveSave(volume.clone()));
            }
        }
        for (volume, cross_volume) in &demand.archive_commit_volumes {
            let limit = if *cross_volume { 3 } else { 1 };
            if self.archive_commits.get(volume).copied().unwrap_or(0) >= limit {
                reasons.push(WorkloadAdmissionBlockReason::ArchiveCommit(volume.clone()));
            }
        }
        if demand.mutation_paths.iter().any(|requested| {
            self.mutations
                .keys()
                .any(|active| paths_conflict(requested, active, path_parents))
        }) {
            reasons.push(WorkloadAdmissionBlockReason::MutationConflict);
        }

        let mut seen = BTreeSet::new();
        for volume in demand
            .read_volumes
            .iter()
            .chain(&demand.write_volumes)
            .chain(&demand.metadata_volumes)
        {
            if seen.insert(volume.clone()) {
                self.volume_blockers(
                    demand,
                    workload,
                    volume,
                    reserved_write_volumes,
                    &mut reasons,
                );
            }
        }
        reasons
    }

    fn volume_blockers(
        &self,
        demand: &WorkloadResourceDemand,
        workload: &CompactWorkload,
        volume: &str,
        reserved_write_volumes: &BTreeSet<String>,
        reasons: &mut Vec<WorkloadAdmissionBlockReason>,
    ) {
        let policy = volume_policy(workload, volume);
        let wants_read = demand.read_volumes.iter().any(|item| item == volume);
        let wants_write = demand.write_volumes.iter().any(|item| item == volume);
        let wants_metadata = demand.metadata_volumes.iter().any(|item| item == volume);
        let reads = self.reads.get(volume).copied().unwrap_or(0);
        let writes = self.writes.get(volume).copied().unwrap_or(0);
        let metadata = self.metadata.get(volume).copied().unwrap_or(0);
        if reads.saturating_add(usize::from(wants_read)) > policy.read_limit {
            reasons.push(WorkloadAdmissionBlockReason::VolumeRead(volume.to_owned()));
        }
        if writes.saturating_add(usize::from(wants_write)) > policy.write_limit {
            reasons.push(WorkloadAdmissionBlockReason::VolumeWrite(volume.to_owned()));
        }
        if metadata.saturating_add(usize::from(wants_metadata)) > policy.metadata_limit {
            reasons.push(WorkloadAdmissionBlockReason::Metadata(volume.to_owned()));
        }

        let (current_pressure, requested_pressure, exclusive_conflict) = match policy.streaming_mode
        {
            WorkloadVolumeStreamingMode::Exclusive => {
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
            WorkloadVolumeStreamingMode::Mixed => (
                reads.saturating_add(writes),
                usize::from(wants_read).saturating_add(usize::from(wants_write)),
                false,
            ),
        };
        if exclusive_conflict {
            reasons.push(WorkloadAdmissionBlockReason::VolumeStreaming(
                volume.to_owned(),
            ));
        }
        if matches!(
            policy.streaming_mode,
            WorkloadVolumeStreamingMode::Exclusive
        ) && reserved_write_volumes.contains(volume)
            && !wants_write
            && wants_metadata
        {
            reasons.push(WorkloadAdmissionBlockReason::WriterReservation(
                volume.to_owned(),
            ));
        }
        let reserve_for_waiting_writer = usize::from(
            reserved_write_volumes.contains(volume)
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
                reasons.push(WorkloadAdmissionBlockReason::WriterReservation(
                    volume.to_owned(),
                ));
            } else {
                reasons.push(WorkloadAdmissionBlockReason::VolumeStreaming(
                    volume.to_owned(),
                ));
            }
        }
    }
}

#[derive(Debug, Default)]
struct BusyArea {
    cpu: u128,
    blocking: u128,
    network: u128,
    extract: u128,
    last_ns: u64,
}

impl BusyArea {
    fn account_to(&mut self, now: u64, resources: &ResourceState) {
        let delta = now.saturating_sub(self.last_ns) as u128;
        self.cpu = self
            .cpu
            .saturating_add((resources.cpu as u128).saturating_mul(delta));
        self.blocking = self
            .blocking
            .saturating_add((resources.blocking as u128).saturating_mul(delta));
        self.network = self
            .network
            .saturating_add((resources.network as u128).saturating_mul(delta));
        self.extract = self
            .extract
            .saturating_add((resources.extract as u128).saturating_mul(delta));
        self.last_ns = now;
    }
}

#[derive(Debug)]
struct ReplayState<'a> {
    workload: &'a CompactWorkload,
    graph: ReplayGraph,
    remaining_deps: Vec<usize>,
    completed: Vec<bool>,
    ready_since: Vec<Option<u64>>,
    queued_since: Vec<Option<u64>>,
    backlog: ReplayBacklog,
    queue: ReplayQueue,
    resources: ResourceState,
    running: BinaryHeap<Reverse<(u64, usize)>>,
    acquired_demands: Vec<Option<WorkloadResourceDemand>>,
    queue_waits: Vec<u64>,
    completion_times: Vec<u64>,
    candidate_histogram: BTreeMap<usize, u64>,
    lookahead_exhaustion: u64,
    admission_blocks: BTreeMap<String, u64>,
    max_running: usize,
    busy_area: BusyArea,
    path_parents: BTreeMap<String, Option<String>>,
    now: u64,
}

impl<'a> ReplayState<'a> {
    fn new(workload: &'a CompactWorkload) -> Result<Self> {
        if workload.work_units.is_empty() {
            return Err(replay_error("compact workload contains no WorkUnits"));
        }
        let graph = ReplayGraph::build(workload)?;
        let remaining_deps = graph.deps.iter().map(Vec::len).collect::<Vec<_>>();
        let path_parents = workload
            .paths
            .iter()
            .map(|path| (path.path_id.clone(), path.parent_id.clone()))
            .collect();
        let mut state = Self {
            workload,
            graph,
            remaining_deps,
            completed: vec![false; workload.work_units.len()],
            ready_since: vec![None; workload.work_units.len()],
            queued_since: vec![None; workload.work_units.len()],
            backlog: ReplayBacklog::default(),
            queue: ReplayQueue::default(),
            resources: ResourceState::default(),
            running: BinaryHeap::new(),
            acquired_demands: vec![None; workload.work_units.len()],
            queue_waits: Vec::new(),
            completion_times: vec![0; workload.work_units.len()],
            candidate_histogram: BTreeMap::new(),
            lookahead_exhaustion: 0,
            admission_blocks: BTreeMap::new(),
            max_running: 0,
            busy_area: BusyArea::default(),
            path_parents,
            now: 0,
        };
        for index in 0..state.remaining_deps.len() {
            if state.remaining_deps[index] == 0 {
                state.mark_ready(index);
            }
        }
        state.refill_frontier();
        Ok(state)
    }

    fn mark_ready(&mut self, unit: usize) {
        if self.ready_since[unit].is_some() || self.completed[unit] {
            return;
        }
        self.ready_since[unit] = Some(self.now);
        self.backlog.push(unit, &self.workload.work_units[unit]);
    }

    fn refill_frontier(&mut self) {
        let limit = self.workload.scheduler.ready_frontier_limit.max(1);
        let routed = self.queue.len().saturating_add(self.running.len());
        let mut remaining = limit.saturating_sub(routed);
        while remaining > 0 {
            let Some(unit) = self.backlog.pop() else {
                break;
            };
            self.queued_since[unit] = Some(self.now);
            self.queue.push(unit, &self.workload.work_units[unit]);
            remaining -= 1;
        }
    }

    fn run(mut self) -> Result<ReplayResult> {
        let total = self.workload.work_units.len();
        let mut completed_count = 0usize;
        while completed_count < total {
            while let Some(group) = self.select_next_group() {
                self.start_group(group)?;
            }
            if completed_count >= total {
                break;
            }
            if self.running.is_empty() {
                if self.queue.len() == 0 && self.backlog.len > 0 {
                    self.refill_frontier();
                    continue;
                }
                return Err(replay_error(format!(
                    "virtual admission deadlock at {} ns: {} queued, {} backlog, {} of {} complete",
                    self.now,
                    self.queue.len(),
                    self.backlog.len,
                    completed_count,
                    total
                )));
            }
            let next_end = self.running.peek().map(|item| item.0 .0).unwrap();
            self.busy_area.account_to(next_end, &self.resources);
            self.now = next_end;
            let mut finished = Vec::new();
            while self
                .running
                .peek()
                .is_some_and(|item| item.0 .0 == self.now)
            {
                let Reverse((_, unit)) = self.running.pop().unwrap();
                finished.push(unit);
            }
            finished.sort_unstable();
            for unit in finished {
                let demand = self.acquired_demands[unit]
                    .take()
                    .expect("running replay unit must retain acquired demand");
                self.resources.release(&demand);
                self.completed[unit] = true;
                self.completion_times[unit] = self.now;
                completed_count = completed_count.saturating_add(1);
                let dependents = self.graph.dependents[unit].clone();
                let work = &self.workload.work_units[unit];
                if work.hdiff_retention_released
                    && !self.resources.hdiff_decoders.remove(&work.identity.node)
                {
                    return Err(replay_error(format!(
                        "decoder retention released without ownership for {:?}",
                        work.identity
                    )));
                }
                for dependent in dependents {
                    self.remaining_deps[dependent] =
                        self.remaining_deps[dependent].saturating_sub(1);
                    if self.remaining_deps[dependent] == 0 {
                        self.mark_ready(dependent);
                    }
                }
            }
            self.refill_frontier();
            // A turn may legitimately admit nothing while existing work finishes and unlocks
            // later DAG/continuation work. The next loop iteration owns admission/deadlock
            // detection after those completions have been applied.
        }
        self.busy_area.account_to(self.now, &self.resources);
        self.finish_result()
    }

    fn select_next_group(&mut self) -> Option<Vec<(usize, WorkloadResourceDemand)>> {
        let leader = self.select_next()?;
        let leader_demand = self.workload.work_units[leader].demand.clone();
        // Match production: reserve each member when it is selected, so
        // every subsequent follower sees the complete admitted vector.
        self.resources.acquire(&leader_demand);
        let mut group = vec![(leader, leader_demand)];
        if self.workload.work_units[leader].batch_class != Some(WorkloadBatchClass::Md5Verify) {
            return Some(group);
        }

        let capacity = self.workload.machine.md5_verify_batch_capacity.max(1);
        while group.len() < capacity {
            let Some(follower) = self.select_md5_batch_follower() else {
                break;
            };
            let mut demand = self.workload.work_units[follower].demand.clone();
            // Production reserves one CPU slot for the whole SIMD MD5 batch. Followers still
            // own their independent volume/network pressure but borrow AsyncIo admission.
            demand.run_class = SchedulerRunClass::AsyncIo;
            self.resources.acquire(&demand);
            group.push((follower, demand));
        }
        Some(group)
    }

    fn select_md5_batch_follower(&mut self) -> Option<usize> {
        let reserved = self.reserved_write_volumes();
        let queued_reuse_commits = self.queue.queued_reuse_commits;
        for priority in [
            SchedulerTaskPriority::Continuation,
            SchedulerTaskPriority::Bulk,
        ] {
            let len = self.lane(priority).units.len();
            for index in 0..len {
                let unit = self.lane(priority).units[index];
                let work = &self.workload.work_units[unit];
                if work.batch_class != Some(WorkloadBatchClass::Md5Verify) {
                    continue;
                }
                let mut demand = work.demand.clone();
                demand.run_class = SchedulerRunClass::AsyncIo;
                let blockers = self.resources.blockers(
                    &demand,
                    self.workload,
                    queued_reuse_commits,
                    &reserved,
                    &self.path_parents,
                );
                self.record_blockers(&blockers);
                if !blockers.is_empty() {
                    continue;
                }
                let unit = self
                    .queue
                    .remove(priority, index, self.workload)
                    .expect("selected MD5 replay follower must exist");
                *self.candidate_histogram.entry(index).or_default() += 1;
                return Some(unit);
            }
        }
        None
    }

    fn select_next(&mut self) -> Option<usize> {
        let reserved = self.reserved_write_volumes();
        let queued_reuse_commits = self.queue.queued_reuse_commits;
        for offset in 0..RUN_SCHEDULE.len() {
            let schedule_index = (self.queue.run_cursor + offset) % RUN_SCHEDULE.len();
            let class = RUN_SCHEDULE[schedule_index];
            if let Some(unit) = self.select_for_class(class, &reserved, queued_reuse_commits) {
                self.queue.run_cursor = (schedule_index + 1) % RUN_SCHEDULE.len();
                return Some(unit);
            }
        }
        None
    }

    fn select_for_class(
        &mut self,
        class: SchedulerRunClass,
        reserved: &BTreeSet<String>,
        queued_reuse_commits: usize,
    ) -> Option<usize> {
        let class_index = run_index(class);
        let force_bulk = self.queue.continuation_streak[class_index]
            >= self.workload.scheduler.continuation_burst.max(1);
        let preferred_network = if class == SchedulerRunClass::AsyncIo {
            let selected = NETWORK_SCHEDULE[self.queue.network_cursor % NETWORK_SCHEDULE.len()];
            self.queue.network_cursor = (self.queue.network_cursor + 1) % NETWORK_SCHEDULE.len();
            Some(selected)
        } else {
            None
        };

        if !force_bulk {
            if let Some(unit) = self.select_from_priority(
                SchedulerTaskPriority::Continuation,
                class,
                preferred_network,
                reserved,
                queued_reuse_commits,
            ) {
                self.queue.continuation_streak[class_index] =
                    self.queue.continuation_streak[class_index].saturating_add(1);
                return Some(unit);
            }
        }
        if let Some(unit) = self.select_from_priority(
            SchedulerTaskPriority::Bulk,
            class,
            preferred_network,
            reserved,
            queued_reuse_commits,
        ) {
            self.queue.continuation_streak[class_index] = 0;
            return Some(unit);
        }
        if force_bulk {
            if let Some(unit) = self.select_from_priority(
                SchedulerTaskPriority::Continuation,
                class,
                preferred_network,
                reserved,
                queued_reuse_commits,
            ) {
                self.queue.continuation_streak[class_index] = 1;
                return Some(unit);
            }
        }
        None
    }

    fn select_from_priority(
        &mut self,
        priority: SchedulerTaskPriority,
        class: SchedulerRunClass,
        preferred_network: Option<SchedulerNetworkClass>,
        reserved: &BTreeSet<String>,
        queued_reuse_commits: usize,
    ) -> Option<usize> {
        let has_preferred = {
            let lane = self.lane(priority);
            preferred_network.is_some_and(|network| lane.has_network(network))
        };
        let preferred = preferred_network.filter(|_| has_preferred);
        let selected =
            self.select_lane_index(priority, class, preferred, reserved, queued_reuse_commits);
        let selected = selected.or_else(|| {
            preferred.and_then(|_| {
                self.select_lane_index(priority, class, None, reserved, queued_reuse_commits)
            })
        })?;
        let unit = self.queue.remove(priority, selected, self.workload)?;
        *self.candidate_histogram.entry(selected).or_default() += 1;
        if selected >= self.workload.scheduler.priority_lookahead.max(1) {
            self.lookahead_exhaustion = self.lookahead_exhaustion.saturating_add(1);
        }
        Some(unit)
    }

    fn select_lane_index(
        &mut self,
        priority: SchedulerTaskPriority,
        class: SchedulerRunClass,
        network: Option<SchedulerNetworkClass>,
        reserved: &BTreeSet<String>,
        queued_reuse_commits: usize,
    ) -> Option<usize> {
        let lookahead = self.workload.scheduler.priority_lookahead.max(1);
        let mut best: Option<((Reverse<u64>, u8, u8, Reverse<usize>, u64, usize), usize)> = None;
        let lane_len = self.lane(priority).units.len();
        for index in 0..lane_len.min(lookahead) {
            let unit = self.lane(priority).units[index];
            let work = &self.workload.work_units[unit];
            if work.demand.run_class != class
                || network.is_some_and(|selected| work.demand.network_class != Some(selected))
            {
                continue;
            }
            let blockers = self.resources.blockers(
                &work.demand,
                self.workload,
                queued_reuse_commits,
                reserved,
                &self.path_parents,
            );
            self.record_blockers(&blockers);
            if !blockers.is_empty() {
                continue;
            }
            let key = self.candidate_key(index, unit, reserved, &self.lane(priority).volume_depth);
            if best.as_ref().is_none_or(|(best_key, _)| key < *best_key) {
                best = Some((key, index));
            }
        }
        if let Some((_, index)) = best {
            return Some(index);
        }
        for index in lookahead.min(lane_len)..lane_len {
            let unit = self.lane(priority).units[index];
            let work = &self.workload.work_units[unit];
            if work.demand.run_class != class
                || network.is_some_and(|selected| work.demand.network_class != Some(selected))
            {
                continue;
            }
            let blockers = self.resources.blockers(
                &work.demand,
                self.workload,
                queued_reuse_commits,
                reserved,
                &self.path_parents,
            );
            self.record_blockers(&blockers);
            if blockers.is_empty() {
                return Some(index);
            }
        }
        None
    }

    fn candidate_key(
        &self,
        index: usize,
        unit: usize,
        reserved: &BTreeSet<String>,
        volume_depth: &BTreeMap<String, usize>,
    ) -> (Reverse<u64>, u8, u8, Reverse<usize>, u64, usize) {
        let work = &self.workload.work_units[unit];
        let ready = self.ready_since[unit].unwrap_or(self.now);
        let age_bucket = self.now.saturating_sub(ready) / AGE_BUCKET_NS;
        let backlog = work
            .demand
            .read_volumes
            .iter()
            .chain(&work.demand.write_volumes)
            .chain(&work.demand.metadata_volumes)
            .map(|volume| volume_depth.get(volume).copied().unwrap_or(0))
            .sum::<usize>();
        let reserved_writer_rank = if work
            .demand
            .write_volumes
            .iter()
            .any(|volume| reserved.contains(volume))
        {
            0
        } else {
            1
        };
        let metadata_rank = if work.demand.metadata_volumes.is_empty() {
            1
        } else {
            0
        };
        (
            Reverse(age_bucket),
            reserved_writer_rank,
            metadata_rank,
            Reverse(backlog),
            work.demand.priority_cost,
            index,
        )
    }

    fn reserved_write_volumes(&self) -> BTreeSet<String> {
        let delay = self.workload.scheduler.volume_write_reservation_delay_ns;
        let mut reserved = BTreeSet::new();
        for &unit in &self.queue.queued_write_units {
            let work = &self.workload.work_units[unit];
            let locally_saturated = match work.demand.run_class {
                SchedulerRunClass::AsyncIo => {
                    work.demand.cpu_on_async
                        && self.resources.cpu >= self.workload.scheduler.cpu_slots
                }
                SchedulerRunClass::Cpu => self.resources.cpu >= self.workload.scheduler.cpu_slots,
                SchedulerRunClass::Blocking => {
                    self.resources.blocking >= self.workload.scheduler.blocking_slots
                }
            } || (work.demand.extract
                && self.resources.extract >= self.workload.scheduler.extract_slots)
                || work.demand.mutation_paths.iter().any(|requested| {
                    self.resources
                        .mutations
                        .keys()
                        .any(|active| paths_conflict(requested, active, &self.path_parents))
                });
            if locally_saturated {
                continue;
            }
            let ready = self.ready_since[unit].unwrap_or(self.now);
            if self.now.saturating_sub(ready) >= delay {
                reserved.extend(work.demand.write_volumes.iter().cloned());
            }
        }
        reserved
    }

    fn start_group(&mut self, group: Vec<(usize, WorkloadResourceDemand)>) -> Result<()> {
        // Coalesced MD5 service is not separable into per-member intrinsic durations. Until a
        // validated batch-service predictor exists, retain the conservative M5 behavior here;
        // observed_batch_services are calibration evidence, not an implicit timing oracle.
        let duration = group
            .iter()
            .map(|(unit, _)| {
                self.workload.work_units[*unit]
                    .observed_service
                    .run_time_ns
                    .value
                    .max(1)
            })
            .max()
            .unwrap_or(1);
        let end = self.now.saturating_add(duration);
        for (unit, demand) in group {
            let queued = self.queued_since[unit].unwrap_or(self.now);
            self.queue_waits.push(self.now.saturating_sub(queued));
            let identity = &self.workload.work_units[unit].identity;
            if demand.hdiff_decoder_start
                && !self.resources.hdiff_decoders.insert(identity.node.clone())
            {
                return Err(replay_error(format!(
                    "duplicate decoder retention acquire for {identity:?}"
                )));
            }
            if identity.phase == WorkUnitPhase::HdiffDecode
                && !self.resources.hdiff_decoders.contains(&identity.node)
            {
                return Err(replay_error(format!(
                    "decode continuation has no retained decoder for {identity:?}"
                )));
            }
            // The group already owns its scalar/volume demand from selection.
            self.acquired_demands[unit] = Some(demand);
            self.running.push(Reverse((end, unit)));
        }
        self.max_running = self.max_running.max(self.running.len());
        Ok(())
    }

    fn record_blockers(&mut self, blockers: &[WorkloadAdmissionBlockReason]) {
        for blocker in blockers {
            let key = format!("{blocker:?}");
            *self.admission_blocks.entry(key).or_default() += 1;
        }
    }

    fn lane(&self, priority: SchedulerTaskPriority) -> &ReplayLane {
        match priority {
            SchedulerTaskPriority::Continuation => &self.queue.continuation,
            SchedulerTaskPriority::Bulk => &self.queue.bulk,
        }
    }

    fn finish_result(self) -> Result<ReplayResult> {
        let makespan = self.now;
        let queue_wait = queue_summary(&self.queue_waits);
        let longest_chain_service_ns = longest_chain_service(self.workload, &self.graph)?;
        let utilization = ReplayResourceUtilization {
            cpu_basis_points: utilization_bp(
                self.busy_area.cpu,
                makespan,
                self.workload.scheduler.cpu_slots,
            ),
            blocking_basis_points: utilization_bp(
                self.busy_area.blocking,
                makespan,
                self.workload.scheduler.blocking_slots,
            ),
            network_basis_points: utilization_bp(
                self.busy_area.network,
                makespan,
                self.workload.scheduler.network_slots,
            ),
            extract_basis_points: utilization_bp(
                self.busy_area.extract,
                makespan,
                self.workload.scheduler.extract_slots,
            ),
        };
        let mut summary = ReplaySummary {
            policy: ReplayPolicy::CurrentProduction,
            makespan_ns: makespan,
            longest_chain_service_ns,
            queue_wait,
            resource_utilization: utilization,
            candidate_index_histogram: self.candidate_histogram,
            lookahead_exhaustion_count: self.lookahead_exhaustion,
            admission_block_breakdown: self.admission_blocks,
            max_concurrently_running_work: self.max_running,
            completed_work_units: self.workload.work_units.len(),
            determinism_fingerprint: String::new(),
        };
        summary.determinism_fingerprint = summary_fingerprint(&summary)?;
        let completion_times_ns = self
            .workload
            .work_units
            .iter()
            .zip(self.completion_times)
            .map(|(unit, completion)| (unit.identity.clone(), completion))
            .collect();
        Ok(ReplayResult {
            summary,
            completion_times_ns,
        })
    }
}

pub fn replay_workload(workload: &CompactWorkload, policy: ReplayPolicy) -> Result<ReplayResult> {
    match policy {
        ReplayPolicy::CurrentProduction => ReplayState::new(workload)?.run(),
    }
}

fn volume_policy(workload: &CompactWorkload, volume: &str) -> WorkloadVolumePolicy {
    workload
        .scheduler
        .volume_policy_overrides
        .iter()
        .find(|override_| override_.volume_id == volume)
        .map(|override_| override_.policy)
        .unwrap_or(workload.scheduler.default_volume_policy)
}

fn paths_conflict(left: &str, right: &str, parents: &BTreeMap<String, Option<String>>) -> bool {
    left == right || is_ancestor(left, right, parents) || is_ancestor(right, left, parents)
}

fn is_ancestor(ancestor: &str, child: &str, parents: &BTreeMap<String, Option<String>>) -> bool {
    let mut current = parents.get(child).and_then(Clone::clone);
    while let Some(path) = current {
        if path == ancestor {
            return true;
        }
        current = parents.get(&path).and_then(Clone::clone);
    }
    false
}

fn increment_all(map: &mut BTreeMap<String, usize>, values: &[String]) {
    for value in values {
        increment(map, value);
    }
}

fn decrement_all(map: &mut BTreeMap<String, usize>, values: &[String]) {
    for value in values {
        decrement(map, value);
    }
}

fn increment(map: &mut BTreeMap<String, usize>, key: &str) {
    *map.entry(key.to_owned()).or_default() += 1;
}

fn decrement(map: &mut BTreeMap<String, usize>, key: &str) {
    let remove = if let Some(value) = map.get_mut(key) {
        *value = value.saturating_sub(1);
        *value == 0
    } else {
        false
    };
    if remove {
        map.remove(key);
    }
}

fn run_index(class: SchedulerRunClass) -> usize {
    match class {
        SchedulerRunClass::AsyncIo => 0,
        SchedulerRunClass::Cpu => 1,
        SchedulerRunClass::Blocking => 2,
    }
}

fn network_index(class: SchedulerNetworkClass) -> usize {
    match class {
        SchedulerNetworkClass::General => 0,
        SchedulerNetworkClass::Vfs => 1,
        SchedulerNetworkClass::Archive => 2,
        SchedulerNetworkClass::ArchiveBackground => 3,
    }
}

fn queue_summary(values: &[u64]) -> ReplayQueueSummary {
    if values.is_empty() {
        return ReplayQueueSummary::default();
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    ReplayQueueSummary {
        p50_ns: percentile(&sorted, 50),
        p95_ns: percentile(&sorted, 95),
        p99_ns: percentile(&sorted, 99),
        max_ns: *sorted.last().unwrap_or(&0),
    }
}

fn percentile(sorted: &[u64], percentile: usize) -> u64 {
    let rank = sorted.len().saturating_mul(percentile).saturating_add(99) / 100;
    sorted[rank.saturating_sub(1).min(sorted.len().saturating_sub(1))]
}

fn utilization_bp(area: u128, makespan_ns: u64, capacity: usize) -> u64 {
    if makespan_ns == 0 || capacity == 0 {
        return 0;
    }
    let denominator = (makespan_ns as u128).saturating_mul(capacity as u128);
    u64::try_from(area.saturating_mul(10_000) / denominator).unwrap_or(u64::MAX)
}

fn longest_chain_service(workload: &CompactWorkload, graph: &ReplayGraph) -> Result<u64> {
    let mut memo = vec![None; workload.work_units.len()];
    let mut visiting = vec![false; workload.work_units.len()];
    fn visit(
        index: usize,
        workload: &CompactWorkload,
        graph: &ReplayGraph,
        memo: &mut [Option<u64>],
        visiting: &mut [bool],
    ) -> Result<u64> {
        if let Some(value) = memo[index] {
            return Ok(value);
        }
        if visiting[index] {
            return Err(replay_error("cycle detected in WorkUnit replay graph"));
        }
        visiting[index] = true;
        let dependency = graph.deps[index]
            .iter()
            .map(|&dep| visit(dep, workload, graph, memo, visiting))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .max()
            .unwrap_or(0);
        let value = dependency.saturating_add(
            workload.work_units[index]
                .observed_service
                .run_time_ns
                .value
                .max(1),
        );
        visiting[index] = false;
        memo[index] = Some(value);
        Ok(value)
    }
    (0..workload.work_units.len())
        .map(|index| visit(index, workload, graph, &mut memo, &mut visiting))
        .collect::<Result<Vec<_>>>()
        .map(|values| values.into_iter().max().unwrap_or(0))
}

fn summary_fingerprint(summary: &ReplaySummary) -> Result<String> {
    let mut canonical = summary.clone();
    canonical.determinism_fingerprint.clear();
    let bytes = serde_json::to_vec(&canonical)?;
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    Ok(format!("fnv1a64:{hash:016x}"))
}

fn replay_error(detail: impl Into<String>) -> Error {
    Error::Message {
        context: "Workload replay error: ",
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_pool::workload::{
        MachineProfile, ObservedService, QuantitySource, SanitizedVolume, SchedulerConfigProfile,
        ServiceQuantity, VolumePolicyOverride, WorkUnitPhase, WorkloadDagHint, WorkloadEdge,
        WorkloadNode, WorkloadStorageReservation, WorkloadTaskOrigin, WorkloadVolumePolicy,
        WorkloadVolumeStreamingMode, COMPACT_WORKLOAD_SCHEMA_VERSION,
    };
    use crate::task_pool::{SchedulerNetworkClass, ServiceEstimate};

    fn config(
        cpu: usize,
        blocking: usize,
        network: usize,
        extract: usize,
    ) -> SchedulerConfigProfile {
        SchedulerConfigProfile {
            cpu_slots: cpu,
            hdiff_decoder_slots: cpu.clamp(1, 2),
            blocking_slots: blocking,
            network_slots: network,
            extract_slots: extract,
            reuse_queue_limit: 64,
            volume_write_reservation_delay_ns: 15_000_000,
            ready_frontier_limit: 256,
            priority_lookahead: 64,
            continuation_burst: 4,
            default_volume_policy: WorkloadVolumePolicy {
                read_limit: 16,
                write_limit: 16,
                metadata_limit: 128,
                streaming_pressure_limit: 32,
                streaming_mode: WorkloadVolumeStreamingMode::Mixed,
            },
            volume_policy_overrides: Vec::<VolumePolicyOverride>::new(),
        }
    }

    fn node(index: usize, deps: Vec<usize>, origin: WorkloadTaskOrigin) -> CompactNode {
        CompactNode {
            node: WorkloadNode {
                id: WorkloadNodeId {
                    run_id: 1,
                    node_id: index,
                },
                task_kind: "Test".to_owned(),
                dag_hint: WorkloadDagHint {
                    origin,
                    depth: deps.len() as u32,
                    local_rank: None,
                },
                expansion_parent: None,
            },
            dependencies: deps
                .into_iter()
                .map(|node_id| WorkloadNodeId { run_id: 1, node_id })
                .collect(),
        }
    }

    fn unit(
        node_id: usize,
        generation: u32,
        phase: WorkUnitPhase,
        priority: SchedulerTaskPriority,
        run: SchedulerRunClass,
        duration: u64,
    ) -> CompactWorkUnit {
        CompactWorkUnit {
            identity: WorkUnitIdentity {
                node: WorkloadNodeId { run_id: 1, node_id },
                task_kind: "Test".to_owned(),
                phase,
                attempt: 1,
                continuation_generation: generation,
            },
            priority,
            demand: WorkloadResourceDemand {
                cpu_on_async: false,
                hdiff_decoder_start: false,
                run_class: run,
                network_class: None,
                read_volumes: vec![],
                write_volumes: vec![],
                metadata_volumes: vec![],
                archive_save_volumes: vec![],
                archive_commit_volumes: vec![],
                extract: false,
                mutation_paths: vec![],
                storage_reservations: Vec::<WorkloadStorageReservation>::new(),
                reuse_probe: false,
                reuse_commit: false,
                priority_cost: duration,
                service_estimate: ServiceEstimate::default(),
            },
            batch_class: None,
            observed_ready_ns: 999_999,
            observed_queue_wait_ns: 0,
            observed_service: ObservedService {
                run_time_ns: ServiceQuantity::observed(duration),
                cpu_cost: ServiceQuantity {
                    value: duration,
                    source: QuantitySource::Estimated,
                },
                network_bytes: ServiceQuantity::unknown(),
                storage_read_bytes: ServiceQuantity::unknown(),
                storage_write_bytes: ServiceQuantity::unknown(),
                metadata_ops: ServiceQuantity::unknown(),
            },
            completion: WorkloadCompletion::Succeeded,
            hdiff_retention_released: false,
        }
    }

    fn workload(nodes: Vec<CompactNode>, units: Vec<CompactWorkUnit>) -> CompactWorkload {
        let edges = nodes
            .iter()
            .flat_map(|node| {
                node.dependencies.iter().map(|dependency| WorkloadEdge {
                    from: dependency.clone(),
                    to: node.node.id.clone(),
                })
            })
            .collect();
        CompactWorkload {
            schema_version: COMPACT_WORKLOAD_SCHEMA_VERSION,
            source_tree: "tree".to_owned(),
            scheduler: config(1, 1, 1, 1),
            machine: MachineProfile {
                os: "test".to_owned(),
                architecture: "test".to_owned(),
                available_parallelism: 1,
                md5_verify_batch_capacity: 1,
            },
            nodes,
            edges,
            paths: vec![],
            volumes: Vec::<SanitizedVolume>::new(),
            work_units: units,
            expansions: vec![],
            observed_batch_services: vec![],
        }
    }

    #[test]
    fn chain_replays_dependency_readiness_not_observed_ready_timestamp() {
        let input = workload(
            vec![
                node(0, vec![], WorkloadTaskOrigin::Root),
                node(1, vec![0], WorkloadTaskOrigin::StaticDependency),
                node(2, vec![1], WorkloadTaskOrigin::StaticDependency),
            ],
            vec![
                unit(
                    0,
                    0,
                    WorkUnitPhase::Generic,
                    SchedulerTaskPriority::Bulk,
                    SchedulerRunClass::Cpu,
                    10,
                ),
                unit(
                    1,
                    0,
                    WorkUnitPhase::Generic,
                    SchedulerTaskPriority::Bulk,
                    SchedulerRunClass::Cpu,
                    20,
                ),
                unit(
                    2,
                    0,
                    WorkUnitPhase::Generic,
                    SchedulerTaskPriority::Bulk,
                    SchedulerRunClass::Cpu,
                    30,
                ),
            ],
        );
        let result = replay_workload(&input, ReplayPolicy::CurrentProduction).unwrap();
        assert_eq!(result.summary.makespan_ns, 60);
        assert_eq!(result.summary.longest_chain_service_ns, 60);
    }

    #[test]
    fn fanout_uses_available_cpu_capacity() {
        let mut input = workload(
            vec![
                node(0, vec![], WorkloadTaskOrigin::Root),
                node(1, vec![], WorkloadTaskOrigin::Root),
                node(2, vec![], WorkloadTaskOrigin::Root),
            ],
            vec![
                unit(
                    0,
                    0,
                    WorkUnitPhase::Generic,
                    SchedulerTaskPriority::Bulk,
                    SchedulerRunClass::Cpu,
                    10,
                ),
                unit(
                    1,
                    0,
                    WorkUnitPhase::Generic,
                    SchedulerTaskPriority::Bulk,
                    SchedulerRunClass::Cpu,
                    10,
                ),
                unit(
                    2,
                    0,
                    WorkUnitPhase::Generic,
                    SchedulerTaskPriority::Bulk,
                    SchedulerRunClass::Cpu,
                    10,
                ),
            ],
        );
        input.scheduler.cpu_slots = 2;
        let result = replay_workload(&input, ReplayPolicy::CurrentProduction).unwrap();
        assert_eq!(result.summary.makespan_ns, 20);
        assert_eq!(result.summary.max_concurrently_running_work, 2);
    }

    #[test]
    fn md5_verify_batch_shares_one_cpu_slot_and_keeps_read_pressure() {
        let mut units = (0..3)
            .map(|node_id| {
                unit(
                    node_id,
                    0,
                    WorkUnitPhase::Generic,
                    SchedulerTaskPriority::Bulk,
                    SchedulerRunClass::Cpu,
                    10,
                )
            })
            .collect::<Vec<_>>();
        for work in &mut units {
            work.identity.task_kind = "Verify".to_owned();
            work.batch_class = Some(WorkloadBatchClass::Md5Verify);
            work.demand.read_volumes = vec!["volume#01".to_owned()];
        }
        let mut input = workload(
            vec![
                node(0, vec![], WorkloadTaskOrigin::Root),
                node(1, vec![], WorkloadTaskOrigin::Root),
                node(2, vec![], WorkloadTaskOrigin::Root),
            ],
            units,
        );
        input.machine.md5_verify_batch_capacity = 3;
        input.scheduler.cpu_slots = 1;
        input.scheduler.default_volume_policy.read_limit = 3;
        input
            .scheduler
            .default_volume_policy
            .streaming_pressure_limit = 3;

        let result = replay_workload(&input, ReplayPolicy::CurrentProduction).unwrap();
        assert_eq!(result.summary.makespan_ns, 10);
        assert_eq!(result.summary.max_concurrently_running_work, 3);
        assert_eq!(result.summary.resource_utilization.cpu_basis_points, 10_000);
        assert_eq!(result.summary.queue_wait.max_ns, 0);

        // Batch capacity is not authority to overcommit a volume. Each
        // follower must be feasible against all already-selected members.
        for (read_limit, pressure_limit, expected_parallelism, expected_makespan) in
            [(1, 3, 1, 30), (2, 3, 2, 20), (3, 1, 1, 30), (3, 2, 2, 20)]
        {
            input.scheduler.default_volume_policy.read_limit = read_limit;
            input
                .scheduler
                .default_volume_policy
                .streaming_pressure_limit = pressure_limit;
            let result = replay_workload(&input, ReplayPolicy::CurrentProduction).unwrap();
            assert_eq!(
                result.summary.max_concurrently_running_work, expected_parallelism,
                "read_limit={read_limit}, pressure_limit={pressure_limit}"
            );
            assert_eq!(result.summary.makespan_ns, expected_makespan);
        }
    }

    #[test]
    fn mixed_resource_vector_is_admitted_atomically() {
        let mut first = unit(
            0,
            0,
            WorkUnitPhase::Generic,
            SchedulerTaskPriority::Bulk,
            SchedulerRunClass::Cpu,
            20,
        );
        first.demand.network_class = Some(SchedulerNetworkClass::General);
        let second = unit(
            1,
            0,
            WorkUnitPhase::Generic,
            SchedulerTaskPriority::Bulk,
            SchedulerRunClass::Cpu,
            10,
        );
        let mut input = workload(
            vec![
                node(0, vec![], WorkloadTaskOrigin::Root),
                node(1, vec![], WorkloadTaskOrigin::Root),
            ],
            vec![first, second],
        );
        input.scheduler.cpu_slots = 1;
        input.scheduler.network_slots = 1;
        let result = replay_workload(&input, ReplayPolicy::CurrentProduction).unwrap();
        assert_eq!(result.summary.makespan_ns, 30);
        assert!(result
            .summary
            .admission_block_breakdown
            .keys()
            .any(|key| key == "Cpu"));
    }

    #[test]
    fn completion_can_unlock_a_previously_blocked_ready_unit_without_false_deadlock() {
        let mut first = unit(
            0,
            0,
            WorkUnitPhase::Generic,
            SchedulerTaskPriority::Bulk,
            SchedulerRunClass::Cpu,
            10,
        );
        let mut blocker = unit(
            1,
            0,
            WorkUnitPhase::Generic,
            SchedulerTaskPriority::Bulk,
            SchedulerRunClass::Cpu,
            20,
        );
        let mut waiting = unit(
            2,
            0,
            WorkUnitPhase::Generic,
            SchedulerTaskPriority::Bulk,
            SchedulerRunClass::Cpu,
            5,
        );
        for work in [&mut first, &mut blocker, &mut waiting] {
            work.demand.priority_cost = 1;
        }
        blocker.demand.mutation_paths = vec!["path#01".to_owned()];
        waiting.demand.mutation_paths = vec!["path#01".to_owned()];

        let mut input = workload(
            vec![
                node(0, vec![], WorkloadTaskOrigin::Root),
                node(1, vec![], WorkloadTaskOrigin::Root),
                node(2, vec![], WorkloadTaskOrigin::Root),
            ],
            vec![first, blocker, waiting],
        );
        input.scheduler.cpu_slots = 2;

        let result = replay_workload(&input, ReplayPolicy::CurrentProduction).unwrap();
        assert_eq!(result.summary.completed_work_units, 3);
        assert_eq!(result.summary.makespan_ns, 25);
        assert!(result
            .summary
            .admission_block_breakdown
            .keys()
            .any(|key| key == "MutationConflict"));
    }

    #[test]
    fn hdiff_replay_keeps_same_node_order_across_decode_slices() {
        let mut prepare = unit(
            0,
            0,
            WorkUnitPhase::HdiffPrepare,
            SchedulerTaskPriority::Bulk,
            SchedulerRunClass::Cpu,
            15,
        );
        prepare.completion = WorkloadCompletion::Continued;
        let mut first = unit(
            0,
            1,
            WorkUnitPhase::HdiffDecode,
            SchedulerTaskPriority::Continuation,
            SchedulerRunClass::AsyncIo,
            10,
        );
        first.demand.cpu_on_async = true;
        first.demand.hdiff_decoder_start = true;
        first.completion = WorkloadCompletion::Continued;
        let mut second = unit(
            0,
            2,
            WorkUnitPhase::HdiffDecode,
            SchedulerTaskPriority::Continuation,
            SchedulerRunClass::AsyncIo,
            5,
        );
        second.demand.cpu_on_async = true;
        second.hdiff_retention_released = true;
        second.completion = WorkloadCompletion::Continued;
        let commit = unit(
            0,
            3,
            WorkUnitPhase::HdiffCommit,
            SchedulerTaskPriority::Continuation,
            SchedulerRunClass::Cpu,
            25,
        );
        let input = workload(
            vec![node(0, vec![], WorkloadTaskOrigin::Root)],
            vec![prepare, first, second, commit],
        );
        let result = replay_workload(&input, ReplayPolicy::CurrentProduction).unwrap();
        assert_eq!(result.summary.makespan_ns, 55);
        let completion = input
            .work_units
            .iter()
            .map(|work| result.completion_times_ns[&work.identity])
            .collect::<Vec<_>>();
        assert_eq!(completion, [15, 25, 30, 55]);
    }

    #[test]
    fn dynamic_expansion_children_are_revealed_by_parent_workunit() {
        let parent = node(0, vec![], WorkloadTaskOrigin::Root);
        let parent_unit = WorkUnitIdentity {
            node: parent.node.id.clone(),
            task_kind: "Test".to_owned(),
            phase: WorkUnitPhase::Generic,
            attempt: 1,
            continuation_generation: 0,
        };
        let mut child = node(1, vec![], WorkloadTaskOrigin::DynamicExpansion);
        child.node.expansion_parent = Some(parent_unit.clone());
        let mut parent_work = unit(
            0,
            0,
            WorkUnitPhase::Generic,
            SchedulerTaskPriority::Bulk,
            SchedulerRunClass::Cpu,
            10,
        );
        parent_work.completion = WorkloadCompletion::Expanded;
        let child_work = unit(
            1,
            0,
            WorkUnitPhase::Generic,
            SchedulerTaskPriority::Continuation,
            SchedulerRunClass::Cpu,
            20,
        );
        let mut input = workload(vec![parent, child], vec![parent_work, child_work]);
        input.expansions.push(CompactExpansion {
            parent: parent_unit,
            new_nodes: vec![WorkloadNodeId {
                run_id: 1,
                node_id: 1,
            }],
            new_edges: vec![],
        });
        let result = replay_workload(&input, ReplayPolicy::CurrentProduction).unwrap();
        assert_eq!(result.summary.makespan_ns, 30);
    }

    #[test]
    fn repeated_replay_is_byte_stable_at_summary_level() {
        let input = workload(
            vec![
                node(0, vec![], WorkloadTaskOrigin::Root),
                node(1, vec![], WorkloadTaskOrigin::Root),
            ],
            vec![
                unit(
                    0,
                    0,
                    WorkUnitPhase::Generic,
                    SchedulerTaskPriority::Bulk,
                    SchedulerRunClass::Cpu,
                    10,
                ),
                unit(
                    1,
                    0,
                    WorkUnitPhase::Generic,
                    SchedulerTaskPriority::Bulk,
                    SchedulerRunClass::Cpu,
                    20,
                ),
            ],
        );
        let first = replay_workload(&input, ReplayPolicy::CurrentProduction).unwrap();
        let second = replay_workload(&input, ReplayPolicy::CurrentProduction).unwrap();
        assert_eq!(first.summary, second.summary);
        assert_eq!(first.completion_times_ns, second.completion_times_ns);
        assert!(first
            .summary
            .determinism_fingerprint
            .starts_with("fnv1a64:"));
    }
}
