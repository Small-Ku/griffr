use std::cmp::Reverse;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Instant;

use rapidhash::{RapidHashMap as HashMap, RapidHashSet as HashSet};

use super::super::global_capacity::{GlobalAdmission, GlobalCapacityLease, GlobalCapacityRunner};
use super::super::observatory::SchedulerTraceRecorder;
use super::super::routing::{run_class, NetworkClass, ResourceRequest, RunClass};
use super::super::TaskPriority;
use super::resources::{AdmissionSnapshot, ResourceState};
use crate::task_pool::{AdmissionBlockReason, NodeId, Task, TaskPoolConfig};

pub(crate) const CONTINUATION_BURST: usize = 4;
pub(crate) const PRIORITY_LOOKAHEAD: usize = 64;
const RUN_SCHEDULE: [RunClass; 4] = [
    RunClass::AsyncIo,
    RunClass::Cpu,
    RunClass::Blocking,
    RunClass::AsyncIo,
];
const NETWORK_SCHEDULE: [NetworkClass; 8] = [
    NetworkClass::General,
    NetworkClass::General,
    NetworkClass::General,
    NetworkClass::General,
    NetworkClass::Archive,
    NetworkClass::Archive,
    NetworkClass::Vfs,
    NetworkClass::ArchiveBackground,
];

trait SharedAdmissionGate {
    fn allows(&mut self, request: &ResourceRequest) -> bool;
    fn explain_block(&mut self, request: &ResourceRequest) -> Vec<AdmissionBlockReason>;
    fn acquire(&mut self, request: &ResourceRequest) -> Option<GlobalCapacityLease>;
}

#[cfg(test)]
struct LocalOnlyAdmission;

#[cfg(test)]
impl SharedAdmissionGate for LocalOnlyAdmission {
    fn allows(&mut self, _request: &ResourceRequest) -> bool {
        true
    }

    fn explain_block(&mut self, _request: &ResourceRequest) -> Vec<AdmissionBlockReason> {
        Vec::new()
    }

    fn acquire(&mut self, _request: &ResourceRequest) -> Option<GlobalCapacityLease> {
        None
    }
}

impl SharedAdmissionGate for GlobalAdmission<'_> {
    fn allows(&mut self, request: &ResourceRequest) -> bool {
        GlobalAdmission::allows(self, request)
    }

    fn explain_block(&mut self, request: &ResourceRequest) -> Vec<AdmissionBlockReason> {
        GlobalAdmission::explain_block(self, request)
    }

    fn acquire(&mut self, request: &ResourceRequest) -> Option<GlobalCapacityLease> {
        Some(GlobalAdmission::acquire(self, request))
    }
}

#[derive(Debug)]
pub(super) struct QueuedTask {
    pub(super) node_id: NodeId,
    pub(super) task: Task,
    pub(super) resources: ResourceRequest,
    pub(super) enqueued_at: Instant,
}

#[derive(Debug)]
struct QueueAdmission {
    volume_depth: HashMap<String, usize>,
    run_counts: [usize; 3],
    network_counts: [usize; 4],
}

impl QueueAdmission {
    fn from_queue(queue: &VecDeque<QueuedTask>) -> Self {
        let mut admission = Self {
            volume_depth: HashMap::default(),
            run_counts: [0; 3],
            network_counts: [0; 4],
        };
        for queued in queue {
            admission.add(queued);
        }
        admission
    }

    fn add(&mut self, queued: &QueuedTask) {
        self.run_counts[run_index(queued.resources.run)] =
            self.run_counts[run_index(queued.resources.run)].saturating_add(1);
        if let Some(network) = queued.resources.network {
            self.network_counts[network_index(network)] =
                self.network_counts[network_index(network)].saturating_add(1);
        }
        for volume in queued
            .resources
            .read_volumes
            .iter()
            .chain(&queued.resources.write_volumes)
            .chain(&queued.resources.metadata_volumes)
        {
            *self.volume_depth.entry(volume.clone()).or_default() += 1;
        }
    }

    fn remove(&mut self, queued: &QueuedTask) {
        let run = run_index(queued.resources.run);
        self.run_counts[run] = self.run_counts[run].saturating_sub(1);
        if let Some(network) = queued.resources.network {
            let network = network_index(network);
            self.network_counts[network] = self.network_counts[network].saturating_sub(1);
        }
        for volume in queued
            .resources
            .read_volumes
            .iter()
            .chain(&queued.resources.write_volumes)
            .chain(&queued.resources.metadata_volumes)
        {
            decrement(&mut self.volume_depth, volume);
        }
    }

    fn has_run(&self, class: RunClass) -> bool {
        self.run_counts[run_index(class)] > 0
    }

    fn has_network(&self, network: NetworkClass) -> bool {
        self.network_counts[network_index(network)] > 0
    }
}

#[derive(Debug)]
struct AdmissionCache {
    snapshot: AdmissionSnapshot,
    continuation: QueueAdmission,
    bulk: QueueAdmission,
    reserved_writer_counts: HashMap<String, usize>,
    reserved_writer_nodes: HashSet<NodeId>,
    next_writer_reservation_at: Option<Instant>,
}

impl AdmissionCache {
    fn is_expired(&self, now: Instant) -> bool {
        self.next_writer_reservation_at
            .is_some_and(|deadline| now >= deadline)
    }

    fn remove_task(&mut self, priority: TaskPriority, queued: &QueuedTask) {
        match priority {
            TaskPriority::Continuation => self.continuation.remove(queued),
            TaskPriority::Bulk => self.bulk.remove(queued),
        }

        if queued.resources.reuse_commit {
            self.snapshot.queued_reuse_commits =
                self.snapshot.queued_reuse_commits.saturating_sub(1);
        }

        for reservation in &queued.resources.storage_reservations {
            self.snapshot
                .storage_available_bytes
                .entry(reservation.volume.clone())
                .or_insert_with(|| {
                    crate::available_space(&reservation.probe_path)
                        .ok()
                        .flatten()
                });
        }

        if self.reserved_writer_nodes.remove(&queued.node_id) {
            for volume in &queued.resources.write_volumes {
                decrement(&mut self.reserved_writer_counts, volume);
                if !self.reserved_writer_counts.contains_key(volume) {
                    self.snapshot.reserved_write_volumes.remove(volume);
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct QueueState {
    continuation: VecDeque<QueuedTask>,
    bulk: VecDeque<QueuedTask>,
    continuation_streak: [usize; 3],
    run_cursor: usize,
    network_cursor: usize,
    resources: ResourceState,
    admission_cache: Option<AdmissionCache>,
    #[cfg(test)]
    admission_rebuilds: usize,
}

impl QueueState {
    fn invalidate_admission_cache(&mut self) {
        self.admission_cache = None;
    }

    fn ensure_admission_cache(&mut self, config: &TaskPoolConfig) {
        let now = Instant::now();
        if self
            .admission_cache
            .as_ref()
            .is_some_and(|cache| !cache.is_expired(now))
        {
            return;
        }

        let mut snapshot = AdmissionSnapshot::default();
        let mut storage_probe_paths = HashMap::<String, PathBuf>::default();
        let mut reserved_writer_counts = HashMap::<String, usize>::default();
        let mut reserved_writer_nodes = HashSet::default();
        let mut next_writer_reservation_at = None;

        for queued in self.continuation.iter().chain(&self.bulk) {
            for reservation in &queued.resources.storage_reservations {
                storage_probe_paths
                    .entry(reservation.volume.clone())
                    .or_insert_with(|| reservation.probe_path.clone());
            }
            if queued.resources.reuse_commit {
                snapshot.queued_reuse_commits = snapshot.queued_reuse_commits.saturating_add(1);
            }
            if (queued.resources.run == RunClass::Cpu
                && self.resources.cpu_in_use >= config.cpu_slots)
                || (queued.resources.run == RunClass::Blocking
                    && self.resources.blocking_in_use >= config.blocking_slots)
                || (queued.resources.extract
                    && self.resources.extract_in_use >= config.extract_slots)
                || self
                    .resources
                    .has_mutation_conflict(&queued.resources.mutation_paths)
                || queued.resources.write_volumes.is_empty()
            {
                continue;
            }

            let reservation_at = queued
                .enqueued_at
                .checked_add(config.volume_write_reservation_delay)
                .unwrap_or(queued.enqueued_at);
            if now >= reservation_at {
                reserved_writer_nodes.insert(queued.node_id);
                for volume in &queued.resources.write_volumes {
                    *reserved_writer_counts.entry(volume.clone()).or_default() += 1;
                    snapshot.reserved_write_volumes.insert(volume.clone());
                }
            } else {
                next_writer_reservation_at = Some(
                    next_writer_reservation_at.map_or(reservation_at, |current: Instant| {
                        current.min(reservation_at)
                    }),
                );
            }
        }

        for (volume, probe_path) in storage_probe_paths {
            if self
                .resources
                .storage_reserved_bytes
                .get(&volume)
                .copied()
                .unwrap_or(0)
                == 0
            {
                continue;
            }
            let available = crate::available_space(&probe_path).ok().flatten();
            snapshot.storage_available_bytes.insert(volume, available);
        }

        self.admission_cache = Some(AdmissionCache {
            snapshot,
            continuation: QueueAdmission::from_queue(&self.continuation),
            bulk: QueueAdmission::from_queue(&self.bulk),
            reserved_writer_counts,
            reserved_writer_nodes,
            next_writer_reservation_at,
        });
        #[cfg(test)]
        {
            self.admission_rebuilds = self.admission_rebuilds.saturating_add(1);
        }
    }

    fn pop_next<G: SharedAdmissionGate>(
        &mut self,
        config: &TaskPoolConfig,
        blocking_dispatch_available: bool,
        global: &mut G,
    ) -> Option<QueuedTask> {
        self.ensure_admission_cache(config);
        for offset in 0..RUN_SCHEDULE.len() {
            let index = (self.run_cursor + offset) % RUN_SCHEDULE.len();
            let class = RUN_SCHEDULE[index];
            if !blocking_dispatch_available && class != RunClass::AsyncIo {
                continue;
            }
            if let Some(task) = self.pop_runnable(class, config, global) {
                self.run_cursor = (index + 1) % RUN_SCHEDULE.len();
                return Some(task);
            }
        }
        None
    }

    fn pop_next_observed<G: SharedAdmissionGate>(
        &mut self,
        config: &TaskPoolConfig,
        blocking_dispatch_available: bool,
        trace: &mut SchedulerTraceRecorder,
        ready_backlog_len: usize,
        global: &mut G,
    ) -> Option<QueuedTask> {
        debug_assert!(trace.enabled());
        self.ensure_admission_cache(config);
        let ready_frontier_len = self.continuation.len().saturating_add(self.bulk.len());
        for offset in 0..RUN_SCHEDULE.len() {
            let index = (self.run_cursor + offset) % RUN_SCHEDULE.len();
            let class = RUN_SCHEDULE[index];
            if !blocking_dispatch_available && class != RunClass::AsyncIo {
                continue;
            }
            if let Some(task) = self.pop_runnable_observed(
                class,
                config,
                trace,
                ready_frontier_len,
                ready_backlog_len,
                global,
            ) {
                self.run_cursor = (index + 1) % RUN_SCHEDULE.len();
                return Some(task);
            }
        }
        None
    }

    fn pop_md5_verify_for_batch<G: SharedAdmissionGate>(
        &mut self,
        config: &TaskPoolConfig,
        global: &mut G,
    ) -> Option<QueuedTask> {
        self.ensure_admission_cache(config);

        let continuation_index = {
            let cache = self
                .admission_cache
                .as_ref()
                .expect("admission cache must exist while selecting MD5 verify batch");
            md5_verify_batch_index(
                &self.continuation,
                &self.resources,
                config,
                &cache.snapshot,
                global,
            )
        };
        if let Some(index) = continuation_index {
            let queued = self
                .continuation
                .remove(index)
                .expect("selected continuation task must exist");
            self.admission_cache
                .as_mut()
                .expect("admission cache must exist while selecting MD5 verify batch")
                .remove_task(TaskPriority::Continuation, &queued);
            return Some(queued);
        }

        let bulk_index = {
            let cache = self
                .admission_cache
                .as_ref()
                .expect("admission cache must exist while selecting MD5 verify batch");
            md5_verify_batch_index(&self.bulk, &self.resources, config, &cache.snapshot, global)
        };
        let index = bulk_index?;
        let queued = self
            .bulk
            .remove(index)
            .expect("selected bulk task must exist");
        self.admission_cache
            .as_mut()
            .expect("admission cache must exist while selecting MD5 verify batch")
            .remove_task(TaskPriority::Bulk, &queued);
        Some(queued)
    }

    fn pop_md5_verify_for_batch_observed<G: SharedAdmissionGate>(
        &mut self,
        config: &TaskPoolConfig,
        trace: &mut SchedulerTraceRecorder,
        ready_backlog_len: usize,
        global: &mut G,
    ) -> Option<QueuedTask> {
        debug_assert!(trace.enabled());
        self.ensure_admission_cache(config);
        let ready_frontier_len = self.continuation.len().saturating_add(self.bulk.len());

        let continuation_index = {
            let cache = self
                .admission_cache
                .as_ref()
                .expect("admission cache must exist while selecting MD5 verify batch");
            md5_verify_batch_index_observed(
                &self.continuation,
                TaskPriority::Continuation,
                &self.resources,
                config,
                &cache.snapshot,
                trace,
                global,
            )
        };
        if let Some(index) = continuation_index {
            let queued = self
                .continuation
                .remove(index)
                .expect("selected continuation task must exist");
            self.admission_cache
                .as_mut()
                .expect("admission cache must exist while selecting MD5 verify batch")
                .remove_task(TaskPriority::Continuation, &queued);
            trace.decision(
                ready_frontier_len,
                ready_backlog_len,
                TaskPriority::Continuation,
                index,
                queued.resources.run,
                queued.resources.network,
                true,
            );
            return Some(queued);
        }

        let bulk_index = {
            let cache = self
                .admission_cache
                .as_ref()
                .expect("admission cache must exist while selecting MD5 verify batch");
            md5_verify_batch_index_observed(
                &self.bulk,
                TaskPriority::Bulk,
                &self.resources,
                config,
                &cache.snapshot,
                trace,
                global,
            )
        };
        let index = bulk_index?;
        let queued = self
            .bulk
            .remove(index)
            .expect("selected bulk task must exist");
        self.admission_cache
            .as_mut()
            .expect("admission cache must exist while selecting MD5 verify batch")
            .remove_task(TaskPriority::Bulk, &queued);
        trace.decision(
            ready_frontier_len,
            ready_backlog_len,
            TaskPriority::Bulk,
            index,
            queued.resources.run,
            queued.resources.network,
            true,
        );
        Some(queued)
    }

    fn pop_runnable<G: SharedAdmissionGate>(
        &mut self,
        class: RunClass,
        config: &TaskPoolConfig,
        global: &mut G,
    ) -> Option<QueuedTask> {
        let class_index = run_index(class);
        let force_bulk = self.continuation_streak[class_index] >= CONTINUATION_BURST;
        let preferred_network = if class == RunClass::AsyncIo {
            let selected = NETWORK_SCHEDULE[self.network_cursor % NETWORK_SCHEDULE.len()];
            self.network_cursor = (self.network_cursor + 1) % NETWORK_SCHEDULE.len();
            Some(selected)
        } else {
            None
        };
        if !force_bulk {
            if let Some(task) = self.remove_runnable_from(
                TaskPriority::Continuation,
                class,
                preferred_network,
                config,
                global,
            ) {
                self.continuation_streak[class_index] =
                    self.continuation_streak[class_index].saturating_add(1);
                return Some(task);
            }
        }
        if let Some(task) =
            self.remove_runnable_from(TaskPriority::Bulk, class, preferred_network, config, global)
        {
            self.continuation_streak[class_index] = 0;
            return Some(task);
        }
        if force_bulk {
            if let Some(task) = self.remove_runnable_from(
                TaskPriority::Continuation,
                class,
                preferred_network,
                config,
                global,
            ) {
                self.continuation_streak[class_index] = 1;
                return Some(task);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn pop_runnable_observed<G: SharedAdmissionGate>(
        &mut self,
        class: RunClass,
        config: &TaskPoolConfig,
        trace: &mut SchedulerTraceRecorder,
        ready_frontier_len: usize,
        ready_backlog_len: usize,
        global: &mut G,
    ) -> Option<QueuedTask> {
        let class_index = run_index(class);
        let force_bulk = self.continuation_streak[class_index] >= CONTINUATION_BURST;
        let preferred_network = if class == RunClass::AsyncIo {
            let selected = NETWORK_SCHEDULE[self.network_cursor % NETWORK_SCHEDULE.len()];
            self.network_cursor = (self.network_cursor + 1) % NETWORK_SCHEDULE.len();
            Some(selected)
        } else {
            None
        };
        if !force_bulk {
            if let Some(task) = self.remove_runnable_from_observed(
                TaskPriority::Continuation,
                class,
                preferred_network,
                config,
                trace,
                ready_frontier_len,
                ready_backlog_len,
                global,
            ) {
                self.continuation_streak[class_index] =
                    self.continuation_streak[class_index].saturating_add(1);
                return Some(task);
            }
        }
        if let Some(task) = self.remove_runnable_from_observed(
            TaskPriority::Bulk,
            class,
            preferred_network,
            config,
            trace,
            ready_frontier_len,
            ready_backlog_len,
            global,
        ) {
            self.continuation_streak[class_index] = 0;
            return Some(task);
        }
        if force_bulk {
            if let Some(task) = self.remove_runnable_from_observed(
                TaskPriority::Continuation,
                class,
                preferred_network,
                config,
                trace,
                ready_frontier_len,
                ready_backlog_len,
                global,
            ) {
                self.continuation_streak[class_index] = 1;
                return Some(task);
            }
        }
        None
    }

    fn remove_runnable_from<G: SharedAdmissionGate>(
        &mut self,
        priority: TaskPriority,
        class: RunClass,
        preferred_network: Option<NetworkClass>,
        config: &TaskPoolConfig,
        global: &mut G,
    ) -> Option<QueuedTask> {
        let cache = self
            .admission_cache
            .as_ref()
            .expect("admission cache must exist while selecting tasks");
        let (queue, queue_admission) = match priority {
            TaskPriority::Continuation => (&mut self.continuation, &cache.continuation),
            TaskPriority::Bulk => (&mut self.bulk, &cache.bulk),
        };
        if !queue_admission.has_run(class) {
            return None;
        }
        let preferred_network =
            preferred_network.filter(|network| queue_admission.has_network(*network));
        let selected = remove_runnable(
            queue,
            class,
            preferred_network,
            &self.resources,
            config,
            &cache.snapshot,
            &queue_admission.volume_depth,
            global,
        );
        if let Some(ref queued) = selected {
            self.admission_cache
                .as_mut()
                .expect("admission cache must exist while selecting tasks")
                .remove_task(priority, queued);
        }
        selected
    }

    #[allow(clippy::too_many_arguments)]
    fn remove_runnable_from_observed<G: SharedAdmissionGate>(
        &mut self,
        priority: TaskPriority,
        class: RunClass,
        preferred_network: Option<NetworkClass>,
        config: &TaskPoolConfig,
        trace: &mut SchedulerTraceRecorder,
        ready_frontier_len: usize,
        ready_backlog_len: usize,
        global: &mut G,
    ) -> Option<QueuedTask> {
        let cache = self
            .admission_cache
            .as_ref()
            .expect("admission cache must exist while selecting tasks");
        let (queue, queue_admission) = match priority {
            TaskPriority::Continuation => (&mut self.continuation, &cache.continuation),
            TaskPriority::Bulk => (&mut self.bulk, &cache.bulk),
        };
        if !queue_admission.has_run(class) {
            return None;
        }
        let preferred_network =
            preferred_network.filter(|network| queue_admission.has_network(*network));
        let selected = remove_runnable_observed(
            queue,
            priority,
            class,
            preferred_network,
            &self.resources,
            config,
            &cache.snapshot,
            &queue_admission.volume_depth,
            trace,
            global,
        );
        if let Some((index, ref queued)) = selected {
            trace.decision(
                ready_frontier_len,
                ready_backlog_len,
                priority,
                index,
                queued.resources.run,
                queued.resources.network,
                false,
            );
            self.admission_cache
                .as_mut()
                .expect("admission cache must exist while selecting tasks")
                .remove_task(priority, queued);
        }
        selected.map(|(_, queued)| queued)
    }
}

fn remove_runnable<G: SharedAdmissionGate>(
    queue: &mut VecDeque<QueuedTask>,
    class: RunClass,
    preferred_network: Option<NetworkClass>,
    resources: &ResourceState,
    config: &TaskPoolConfig,
    admission: &AdmissionSnapshot,
    volume_depth: &HashMap<String, usize>,
    global: &mut G,
) -> Option<QueuedTask> {
    let now = Instant::now();
    let preferred = runnable_index(
        queue,
        class,
        preferred_network,
        resources,
        config,
        admission,
        volume_depth,
        now,
        global,
    );
    // An unrestricted probe has already checked the entire eligible lane.
    // Only retry when relaxing a real network-class restriction.
    let fallback = if preferred.is_some() || preferred_network.is_none() {
        preferred
    } else {
        runnable_index(
            queue,
            class,
            None,
            resources,
            config,
            admission,
            volume_depth,
            now,
            global,
        )
    };
    fallback.and_then(|index| queue.remove(index))
}

#[allow(clippy::too_many_arguments)]
fn remove_runnable_observed<G: SharedAdmissionGate>(
    queue: &mut VecDeque<QueuedTask>,
    priority: TaskPriority,
    class: RunClass,
    preferred_network: Option<NetworkClass>,
    resources: &ResourceState,
    config: &TaskPoolConfig,
    admission: &AdmissionSnapshot,
    volume_depth: &HashMap<String, usize>,
    trace: &mut SchedulerTraceRecorder,
    global: &mut G,
) -> Option<(usize, QueuedTask)> {
    let now = Instant::now();
    let preferred = runnable_index_observed(
        queue,
        priority,
        class,
        preferred_network,
        resources,
        config,
        admission,
        volume_depth,
        now,
        trace,
        global,
    );
    // An unrestricted probe has already checked the entire eligible lane.
    // Only retry when relaxing a real network-class restriction.
    let fallback = if preferred.is_some() || preferred_network.is_none() {
        preferred
    } else {
        runnable_index_observed(
            queue,
            priority,
            class,
            None,
            resources,
            config,
            admission,
            volume_depth,
            now,
            trace,
            global,
        )
    };
    let index = fallback?;
    queue.remove(index).map(|queued| (index, queued))
}

fn candidate_priority_key(
    index: usize,
    queued: &QueuedTask,
    admission: &AdmissionSnapshot,
    volume_depth: &HashMap<String, usize>,
    now: Instant,
) -> (Reverse<u64>, u8, u8, Reverse<usize>, u64, usize) {
    let age_bucket = now.saturating_duration_since(queued.enqueued_at).as_secs() / 5;
    let backlog = queued
        .resources
        .read_volumes
        .iter()
        .chain(&queued.resources.write_volumes)
        .chain(&queued.resources.metadata_volumes)
        .map(|volume| volume_depth.get(volume.as_str()).copied().unwrap_or(0))
        .sum::<usize>();
    let reserved_writer_rank = if queued
        .resources
        .write_volumes
        .iter()
        .any(|volume| admission.reserved_write_volumes.contains(volume))
    {
        0
    } else {
        1
    };
    let metadata_rank = if queued.resources.metadata_volumes.is_empty() {
        1
    } else {
        0
    };
    (
        Reverse(age_bucket),
        reserved_writer_rank,
        metadata_rank,
        Reverse(backlog),
        queued.resources.priority_cost,
        index,
    )
}

#[allow(clippy::too_many_arguments)]
fn runnable_index<G: SharedAdmissionGate>(
    queue: &VecDeque<QueuedTask>,
    class: RunClass,
    network: Option<NetworkClass>,
    resources: &ResourceState,
    config: &TaskPoolConfig,
    admission: &AdmissionSnapshot,
    volume_depth: &HashMap<String, usize>,
    now: Instant,
    global: &mut G,
) -> Option<usize> {
    let mut selected = None;
    for (index, queued) in queue.iter().enumerate().take(PRIORITY_LOOKAHEAD) {
        if queued.resources.run != class
            || network.is_some_and(|selected| queued.resources.network != Some(selected))
            || !resources.can_acquire(&queued.resources, config, admission)
            || !global.allows(&queued.resources)
        {
            continue;
        }
        let key = candidate_priority_key(index, queued, admission, volume_depth, now);
        if selected
            .as_ref()
            .is_none_or(|(best_key, _)| key < *best_key)
        {
            selected = Some((key, index));
        }
    }
    if let Some((_, index)) = selected {
        return Some(index);
    }

    for (index, queued) in queue.iter().enumerate().skip(PRIORITY_LOOKAHEAD) {
        if queued.resources.run != class
            || network.is_some_and(|selected| queued.resources.network != Some(selected))
            || !resources.can_acquire(&queued.resources, config, admission)
            || !global.allows(&queued.resources)
        {
            continue;
        }
        return Some(index);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn runnable_index_observed<G: SharedAdmissionGate>(
    queue: &VecDeque<QueuedTask>,
    priority: TaskPriority,
    class: RunClass,
    network: Option<NetworkClass>,
    resources: &ResourceState,
    config: &TaskPoolConfig,
    admission: &AdmissionSnapshot,
    volume_depth: &HashMap<String, usize>,
    now: Instant,
    trace: &mut SchedulerTraceRecorder,
    global: &mut G,
) -> Option<usize> {
    let mut selected = None;
    for (index, queued) in queue.iter().enumerate().take(PRIORITY_LOOKAHEAD) {
        if queued.resources.run != class
            || network.is_some_and(|selected| queued.resources.network != Some(selected))
        {
            continue;
        }
        let mut blocked_by = resources.explain_block(&queued.resources, config, admission);
        if blocked_by.is_empty() {
            blocked_by.extend(global.explain_block(&queued.resources));
        }
        let runnable = blocked_by.is_empty();
        trace.considered(
            queued.node_id,
            priority,
            index,
            queued.resources.run,
            queued.resources.network,
            false,
            blocked_by,
        );
        if runnable {
            let key = candidate_priority_key(index, queued, admission, volume_depth, now);
            if selected
                .as_ref()
                .is_none_or(|(best_key, _)| key < *best_key)
            {
                selected = Some((key, index));
            }
        }
    }
    if let Some((_, index)) = selected {
        return Some(index);
    }

    for (index, queued) in queue.iter().enumerate().skip(PRIORITY_LOOKAHEAD) {
        if queued.resources.run != class
            || network.is_some_and(|selected| queued.resources.network != Some(selected))
        {
            continue;
        }
        let mut blocked_by = resources.explain_block(&queued.resources, config, admission);
        if blocked_by.is_empty() {
            blocked_by.extend(global.explain_block(&queued.resources));
        }
        let runnable = blocked_by.is_empty();
        trace.considered(
            queued.node_id,
            priority,
            index,
            queued.resources.run,
            queued.resources.network,
            false,
            blocked_by,
        );
        if runnable {
            return Some(index);
        }
    }
    None
}

fn md5_verify_batch_index<G: SharedAdmissionGate>(
    queue: &VecDeque<QueuedTask>,
    resources: &ResourceState,
    config: &TaskPoolConfig,
    admission: &AdmissionSnapshot,
    global: &mut G,
) -> Option<usize> {
    for (index, queued) in queue.iter().enumerate() {
        if !crate::task_pool::verify::is_md5_verify_task(&queued.task) {
            continue;
        }
        let mut batch_resources = queued.resources.clone();
        // The whole SIMD batch runs on one blocking worker. Additional streams
        // reserve only their I/O pressure; the first stream already owns the
        // batch's single CPU slot.
        batch_resources.run = RunClass::AsyncIo;
        if resources.can_acquire(&batch_resources, config, admission)
            && global.allows(&batch_resources)
        {
            return Some(index);
        }
    }
    None
}

fn md5_verify_batch_index_observed<G: SharedAdmissionGate>(
    queue: &VecDeque<QueuedTask>,
    priority: TaskPriority,
    resources: &ResourceState,
    config: &TaskPoolConfig,
    admission: &AdmissionSnapshot,
    trace: &mut SchedulerTraceRecorder,
    global: &mut G,
) -> Option<usize> {
    for (index, queued) in queue.iter().enumerate() {
        if !crate::task_pool::verify::is_md5_verify_task(&queued.task) {
            continue;
        }
        let mut batch_resources = queued.resources.clone();
        batch_resources.run = RunClass::AsyncIo;
        let mut blocked_by = resources.explain_block(&batch_resources, config, admission);
        if blocked_by.is_empty() {
            blocked_by.extend(global.explain_block(&batch_resources));
        }
        let runnable = blocked_by.is_empty();
        trace.considered(
            queued.node_id,
            priority,
            index,
            batch_resources.run,
            batch_resources.network,
            true,
            blocked_by,
        );
        if runnable {
            return Some(index);
        }
    }
    None
}

fn run_index(class: RunClass) -> usize {
    match class {
        RunClass::AsyncIo => 0,
        RunClass::Cpu => 1,
        RunClass::Blocking => 2,
    }
}

fn network_index(class: NetworkClass) -> usize {
    match class {
        NetworkClass::General => 0,
        NetworkClass::Vfs => 1,
        NetworkClass::Archive => 2,
        NetworkClass::ArchiveBackground => 3,
    }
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

#[derive(Debug)]
pub(crate) struct ScheduledTask {
    pub(crate) node_id: NodeId,
    pub(crate) task: Task,
    pub(crate) resources: ResourceRequest,
    pub(crate) enqueued_at: Instant,
    pub(crate) started_at: Instant,
    pub(crate) global_lease: Option<GlobalCapacityLease>,
}

#[derive(Debug, Default)]
pub(crate) struct SchedulerQueue {
    state: QueueState,
}

impl SchedulerQueue {
    pub(crate) fn push(
        &mut self,
        node_id: NodeId,
        task: Task,
        resources: ResourceRequest,
        priority: TaskPriority,
    ) {
        let queued = QueuedTask {
            node_id,
            task,
            resources,
            enqueued_at: Instant::now(),
        };
        match priority {
            TaskPriority::Continuation => self.state.continuation.push_back(queued),
            TaskPriority::Bulk => self.state.bulk.push_back(queued),
        }
        self.state.invalidate_admission_cache();
    }

    #[cfg(test)]
    pub(crate) fn restore_front(&mut self, mut scheduled: ScheduledTask) {
        self.state.resources.release(&scheduled.resources);
        let global_lease = scheduled.global_lease.take();
        // Batched MD5 followers temporarily borrow AsyncIo admission so one SIMD
        // worker owns the CPU slot. If dispatch is rejected, restore the task
        // with its canonical run class before putting it back on the queue.
        scheduled.resources.run = run_class(&scheduled.task);
        self.state.continuation.push_front(QueuedTask {
            node_id: scheduled.node_id,
            task: scheduled.task,
            resources: scheduled.resources,
            enqueued_at: scheduled.enqueued_at,
        });
        self.state.invalidate_admission_cache();
        drop(global_lease);
    }

    #[cfg(test)]
    pub(crate) fn pop_next(
        &mut self,
        config: &TaskPoolConfig,
        blocking_dispatch_available: bool,
    ) -> Option<ScheduledTask> {
        let mut global = LocalOnlyAdmission;
        self.pop_next_with_gate(config, blocking_dispatch_available, &mut global)
    }

    fn pop_next_with_gate<G: SharedAdmissionGate>(
        &mut self,
        config: &TaskPoolConfig,
        blocking_dispatch_available: bool,
        global: &mut G,
    ) -> Option<ScheduledTask> {
        let queued = self
            .state
            .pop_next(config, blocking_dispatch_available, global)?;
        let global_lease = global.acquire(&queued.resources);
        self.state.resources.acquire(&queued.resources);
        Some(ScheduledTask {
            node_id: queued.node_id,
            task: queued.task,
            resources: queued.resources,
            enqueued_at: queued.enqueued_at,
            started_at: Instant::now(),
            global_lease,
        })
    }

    fn pop_next_observed_with_gate<G: SharedAdmissionGate>(
        &mut self,
        config: &TaskPoolConfig,
        blocking_dispatch_available: bool,
        trace: &mut SchedulerTraceRecorder,
        ready_backlog_len: usize,
        global: &mut G,
    ) -> Option<ScheduledTask> {
        let queued = self.state.pop_next_observed(
            config,
            blocking_dispatch_available,
            trace,
            ready_backlog_len,
            global,
        )?;
        let global_lease = global.acquire(&queued.resources);
        self.state.resources.acquire(&queued.resources);
        trace.admitted(
            queued.node_id,
            queued.resources.service_estimate,
            self.state.resources.occupancy(config),
        );
        Some(ScheduledTask {
            node_id: queued.node_id,
            task: queued.task,
            resources: queued.resources,
            enqueued_at: queued.enqueued_at,
            started_at: Instant::now(),
            global_lease,
        })
    }

    #[cfg(test)]
    pub(crate) fn pop_next_observed(
        &mut self,
        config: &TaskPoolConfig,
        blocking_dispatch_available: bool,
        trace: &mut SchedulerTraceRecorder,
        ready_backlog_len: usize,
    ) -> Option<ScheduledTask> {
        if trace.enabled() {
            let mut global = LocalOnlyAdmission;
            self.pop_next_observed_with_gate(
                config,
                blocking_dispatch_available,
                trace,
                ready_backlog_len,
                &mut global,
            )
        } else {
            self.pop_next(config, blocking_dispatch_available)
        }
    }

    pub(crate) fn pop_next_observed_global(
        &mut self,
        config: &TaskPoolConfig,
        blocking_dispatch_available: bool,
        global: &GlobalCapacityRunner,
        trace: &mut SchedulerTraceRecorder,
        ready_backlog_len: usize,
    ) -> Option<ScheduledTask> {
        global.with_admission(|admission| {
            if trace.enabled() {
                self.pop_next_observed_with_gate(
                    config,
                    blocking_dispatch_available,
                    trace,
                    ready_backlog_len,
                    admission,
                )
            } else {
                self.pop_next_with_gate(config, blocking_dispatch_available, admission)
            }
        })
    }

    #[cfg(test)]
    pub(crate) fn pop_md5_verify_batch_member(
        &mut self,
        config: &TaskPoolConfig,
    ) -> Option<ScheduledTask> {
        let mut global = LocalOnlyAdmission;
        self.pop_md5_verify_batch_member_with_gate(config, &mut global)
    }

    fn pop_md5_verify_batch_member_with_gate<G: SharedAdmissionGate>(
        &mut self,
        config: &TaskPoolConfig,
        global: &mut G,
    ) -> Option<ScheduledTask> {
        let queued = self.state.pop_md5_verify_for_batch(config, global)?;
        let mut resources = queued.resources;
        resources.run = RunClass::AsyncIo;
        let global_lease = global.acquire(&resources);
        self.state.resources.acquire(&resources);
        Some(ScheduledTask {
            node_id: queued.node_id,
            task: queued.task,
            resources,
            enqueued_at: queued.enqueued_at,
            started_at: Instant::now(),
            global_lease,
        })
    }

    fn pop_md5_verify_batch_member_observed_with_gate<G: SharedAdmissionGate>(
        &mut self,
        config: &TaskPoolConfig,
        trace: &mut SchedulerTraceRecorder,
        ready_backlog_len: usize,
        global: &mut G,
    ) -> Option<ScheduledTask> {
        let queued = self.state.pop_md5_verify_for_batch_observed(
            config,
            trace,
            ready_backlog_len,
            global,
        )?;
        let mut resources = queued.resources;
        resources.run = RunClass::AsyncIo;
        let global_lease = global.acquire(&resources);
        self.state.resources.acquire(&resources);
        trace.admitted(
            queued.node_id,
            resources.service_estimate,
            self.state.resources.occupancy(config),
        );
        Some(ScheduledTask {
            node_id: queued.node_id,
            task: queued.task,
            resources,
            enqueued_at: queued.enqueued_at,
            started_at: Instant::now(),
            global_lease,
        })
    }

    pub(crate) fn pop_md5_verify_batch_member_observed_global(
        &mut self,
        config: &TaskPoolConfig,
        global: &GlobalCapacityRunner,
        trace: &mut SchedulerTraceRecorder,
        ready_backlog_len: usize,
    ) -> Option<ScheduledTask> {
        global.with_admission(|admission| {
            if trace.enabled() {
                self.pop_md5_verify_batch_member_observed_with_gate(
                    config,
                    trace,
                    ready_backlog_len,
                    admission,
                )
            } else {
                self.pop_md5_verify_batch_member_with_gate(config, admission)
            }
        })
    }

    #[cfg(test)]
    pub(crate) fn release(&mut self, resources: &ResourceRequest) {
        self.state.resources.release(resources);
        self.state.invalidate_admission_cache();
    }

    pub(crate) fn release_observed(
        &mut self,
        node_id: NodeId,
        resources: &ResourceRequest,
        config: &TaskPoolConfig,
        trace: &mut SchedulerTraceRecorder,
    ) {
        self.state.resources.release(resources);
        if trace.enabled() {
            trace.released(node_id, self.state.resources.occupancy(config));
        }
        self.state.invalidate_admission_cache();
    }

    pub(crate) fn restore_front_observed(
        &mut self,
        mut scheduled: ScheduledTask,
        config: &TaskPoolConfig,
        trace: &mut SchedulerTraceRecorder,
    ) {
        self.state.resources.release(&scheduled.resources);
        let global_lease = scheduled.global_lease.take();
        if trace.enabled() {
            trace.released(scheduled.node_id, self.state.resources.occupancy(config));
        }
        scheduled.resources.run = run_class(&scheduled.task);
        self.state.continuation.push_front(QueuedTask {
            node_id: scheduled.node_id,
            task: scheduled.task,
            resources: scheduled.resources,
            enqueued_at: scheduled.enqueued_at,
        });
        self.state.invalidate_admission_cache();
        drop(global_lease);
    }

    pub(crate) fn queued_len(&self) -> usize {
        self.state
            .continuation
            .len()
            .saturating_add(self.state.bulk.len())
    }

    #[cfg(test)]
    pub(crate) fn admission_rebuilds(&self) -> usize {
        self.state.admission_rebuilds
    }
}
