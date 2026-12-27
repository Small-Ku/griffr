use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use compio::dispatcher::Dispatcher;
use futures_util::FutureExt;
use tracing::debug;

use super::graph::{ReadyTask, TaskGraph, TaskRun};
use super::runner::{run_async_task, run_blocking_task};
use super::types::{
    Task, TaskOutcome, TaskPoolConfig, TaskPoolResult, TaskPoolRunner, TaskPoolRunnerGroup,
    TaskProgress, WorkerEvent,
};

const PROGRESS_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const COORDINATOR_POLL_INTERVAL: Duration = Duration::from_millis(100);
const BLOCKING_DISPATCH_RETRY_DELAY: Duration = Duration::from_millis(10);
const MAX_IDLE_BLOCKING_DISPATCH_RETRIES: usize = 100;
const MAX_WORKER_EVENTS_PER_TICK: usize = 256;
const MAX_TASK_FINISHES_PER_TICK: usize = 256;

mod global_capacity;

#[cfg(feature = "hdiff-patch")]
pub(crate) use global_capacity::HdiffMemoryLease;
pub(crate) use global_capacity::{GlobalCapacityAuthority, GlobalCapacityRunner};
mod metrics;
mod observatory;
mod progress;
mod queue;
#[cfg(all(test, feature = "hdiff-patch"))]
#[path = "scheduler/tests/retention.rs"]
mod retention_tests;
mod routing;

use metrics::SchedulerMetrics;
use observatory::SchedulerTraceRecorder;
use progress::TaskProgressReducer;
use queue::{ScheduledTask, SchedulerQueue};
use routing::{
    run_class, task_path, task_resources_cached, ResourceRequest, RunClass, VolumeKeyCache,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskPriority {
    Continuation,
    Bulk,
}

struct TaskFinish {
    global_lease: Option<global_capacity::GlobalCapacityLease>,
    node_id: super::graph::NodeId,
    path: String,
    resources: ResourceRequest,
    queue_wait: Duration,
    run_time: Duration,
    observed_storage_read_bytes: Option<u64>,
    run: TaskRun,
}

/// A coordinator error must not return to an installation caller while a
/// dispatched worker can still write. Drop the coordinator sender first,
/// then consume any outstanding finishes (including their capacity leases).
struct DrainWorkerFinishes(flume::Receiver<TaskFinish>);

impl Drop for DrainWorkerFinishes {
    fn drop(&mut self) {
        while let Ok(finish) = self.0.recv() {
            drop(finish);
        }
    }
}

enum DispatchAttempt {
    Submitted,
    BlockingPoolBusy(Vec<ScheduledTask>),
}

#[derive(Debug)]
struct ReadyBacklog {
    continuation: [VecDeque<ReadyTask>; 3],
    bulk: [VecDeque<ReadyTask>; 3],
    continuation_cursor: usize,
    bulk_cursor: usize,
    len: usize,
    peak_len: usize,
}

impl Default for ReadyBacklog {
    fn default() -> Self {
        Self {
            continuation: std::array::from_fn(|_| VecDeque::new()),
            bulk: std::array::from_fn(|_| VecDeque::new()),
            continuation_cursor: 0,
            bulk_cursor: 0,
            len: 0,
            peak_len: 0,
        }
    }
}

impl ReadyBacklog {
    fn extend(&mut self, ready: Vec<ReadyTask>) {
        for ready in ready {
            let class = run_class_index(run_class(&ready.task));
            if ready.dag_hint.uses_continuation_lane() {
                self.continuation[class].push_back(ready);
            } else {
                self.bulk[class].push_back(ready);
            }
            self.len = self.len.saturating_add(1);
        }
        self.peak_len = self.peak_len.max(self.len);
    }

    fn pop(&mut self) -> Option<ReadyTask> {
        let task = pop_ready_class(&mut self.continuation, &mut self.continuation_cursor)
            .or_else(|| pop_ready_class(&mut self.bulk, &mut self.bulk_cursor));
        if task.is_some() {
            self.len = self.len.saturating_sub(1);
        }
        task
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }
}

fn run_class_index(class: RunClass) -> usize {
    match class {
        RunClass::AsyncIo => 0,
        RunClass::Cpu => 1,
        RunClass::Blocking => 2,
    }
}

fn pop_ready_class(queues: &mut [VecDeque<ReadyTask>; 3], cursor: &mut usize) -> Option<ReadyTask> {
    for offset in 0..queues.len() {
        let index = cursor.saturating_add(offset) % queues.len();
        if let Some(task) = queues[index].pop_front() {
            *cursor = (index + 1) % queues.len();
            return Some(task);
        }
    }
    None
}

fn record_worker_event(
    progress: &mut TaskProgressReducer,
    outcomes: &mut Vec<TaskOutcome>,
    event: WorkerEvent,
) {
    progress.handle(&event);
    match event {
        WorkerEvent::Retried { path, reason } => {
            debug!(path = %path, reason = %reason, "task retry scheduled");
        }
        WorkerEvent::Outcome(outcome) => outcomes.push(outcome),
        WorkerEvent::Progress { .. } => {}
    }
}

fn complete_task(
    finish: TaskFinish,
    in_flight: &mut usize,
    queue: &mut SchedulerQueue,
    metrics: &SchedulerMetrics,
    graph: &mut TaskGraph,
    event_tx: &flume::Sender<WorkerEvent>,
    ready_backlog: &mut ReadyBacklog,
    config: &TaskPoolConfig,
    scheduler_trace: &mut SchedulerTraceRecorder,
) -> Result<()> {
    let TaskFinish {
        global_lease,
        node_id,
        path,
        resources,
        queue_wait,
        run_time,
        observed_storage_read_bytes,
        run,
    } = finish;
    *in_flight = (*in_flight).saturating_sub(1);
    queue.release_observed(node_id, &resources, config, scheduler_trace);
    drop(global_lease);
    metrics.record(queue_wait, run_time, &resources);
    scheduler_trace.finished(
        node_id,
        &run,
        queue_wait,
        run_time,
        observed_storage_read_bytes,
    );
    if let Some((reason, report)) = run.failure_details() {
        if report {
            let _ = event_tx.send(WorkerEvent::failed(path.clone(), reason.to_string()));
        }
    }
    let expansion_parent =
        matches!(&run, TaskRun::Expand(_) | TaskRun::ExpandThen { .. }).then_some(node_id);
    let previous_node_count = graph.node_count();
    let ready = graph.finish(node_id, run)?;
    scheduler_trace.capture_graph_range(
        graph,
        previous_node_count,
        graph.node_count(),
        &ready,
        expansion_parent,
    );
    scheduler_trace.created_range(previous_node_count, graph.node_count());
    scheduler_trace.ready_tasks(&ready);
    ready_backlog.extend(ready);
    Ok(())
}

fn complete_task_batch(
    first: TaskFinish,
    finish_rx: &flume::Receiver<TaskFinish>,
    in_flight: &mut usize,
    queue: &mut SchedulerQueue,
    metrics: &SchedulerMetrics,
    graph: &mut TaskGraph,
    event_tx: &flume::Sender<WorkerEvent>,
    ready_backlog: &mut ReadyBacklog,
    config: &TaskPoolConfig,
    scheduler_trace: &mut SchedulerTraceRecorder,
) -> Result<()> {
    complete_task(
        first,
        in_flight,
        queue,
        metrics,
        graph,
        event_tx,
        ready_backlog,
        config,
        scheduler_trace,
    )?;
    for _ in 1..MAX_TASK_FINISHES_PER_TICK {
        let Ok(finish) = finish_rx.try_recv() else {
            break;
        };
        complete_task(
            finish,
            in_flight,
            queue,
            metrics,
            graph,
            event_tx,
            ready_backlog,
            config,
            scheduler_trace,
        )?;
    }
    Ok(())
}

fn build_dispatcher(config: &TaskPoolConfig) -> Result<Arc<Dispatcher>> {
    let mut proactor_builder = compio::driver::ProactorBuilder::new();
    proactor_builder.thread_pool_limit(config.blocking_pool_limit);
    Ok(Arc::new(
        Dispatcher::builder()
            .worker_threads(NonZeroUsize::new(config.dispatcher_threads).ok_or_else(|| {
                Error::Message {
                    context: "Task pool error: ",
                    detail: "dispatcher threads must be non-zero".to_string(),
                }
            })?)
            .proactor_builder(proactor_builder)
            .build()
            .map_err(|error| Error::Message {
                context: "Task pool error: ",
                detail: format!("Failed to create task-pool dispatcher: {error}"),
            })?,
    ))
}

fn runner_with_dispatcher(
    config: TaskPoolConfig,
    dispatcher: Arc<Dispatcher>,
    global_capacity: GlobalCapacityRunner,
) -> Result<TaskPoolRunner> {
    validate_config(&config)?;
    Ok(TaskPoolRunner {
        config,
        dispatcher,
        global_capacity,
    })
}

impl TaskPoolRunnerGroup {
    pub fn new(config: TaskPoolConfig) -> Result<Self> {
        validate_config(&config)?;
        Ok(Self {
            dispatcher: build_dispatcher(&config)?,
            dispatcher_threads: config.dispatcher_threads,
            blocking_pool_limit: config.blocking_pool_limit,
            global_capacity: GlobalCapacityAuthority::new(&config),
        })
    }

    pub fn runner(&self, mut config: TaskPoolConfig) -> Result<TaskPoolRunner> {
        config.dispatcher_threads = self.dispatcher_threads;
        config.blocking_pool_limit = self.blocking_pool_limit;
        let global_capacity = self.global_capacity.register();
        runner_with_dispatcher(config, self.dispatcher.clone(), global_capacity)
    }
}

impl TaskPoolRunner {
    pub fn new(config: TaskPoolConfig) -> Result<Self> {
        validate_config(&config)?;
        let dispatcher = build_dispatcher(&config)?;
        let global_capacity = GlobalCapacityAuthority::new(&config).register();
        runner_with_dispatcher(config, dispatcher, global_capacity)
    }

    pub fn run_batch(
        &mut self,
        root_tasks: Vec<Task>,
        progress: TaskProgress,
    ) -> Result<TaskPoolResult> {
        self.run_graph(TaskGraph::from_tasks(root_tasks), progress)
    }

    pub(crate) fn run_install_files(
        &mut self,
        root_tasks: Vec<Task>,
        progress: TaskProgress,
        install_root: &std::path::Path,
    ) -> Result<TaskPoolResult> {
        self.run_install_graph(TaskGraph::from_tasks(root_tasks), progress, install_root)
    }

    /// Execute an install-change graph whose payload outputs may be incomplete
    /// until the caller completes the transaction. The caller must hold the
    /// installation's write lock across planning, execution and metadata commit.
    pub fn run_install_graph(
        &mut self,
        graph: TaskGraph,
        progress: TaskProgress,
        install_root: &std::path::Path,
    ) -> Result<TaskPoolResult> {
        if crate::read_install_change(install_root)?.is_none() {
            return Err(Error::Message {
                context: "Install change error: ",
                detail: "Direct writes require an active install change".into(),
            });
        }
        self.run_graph_with_direct_writes(graph, progress, Some(install_root))
    }

    pub fn run_graph(
        &mut self,
        graph: TaskGraph,
        progress: TaskProgress,
    ) -> Result<TaskPoolResult> {
        self.run_graph_with_direct_writes(graph, progress, None)
    }

    fn run_graph_with_direct_writes(
        &mut self,
        mut graph: TaskGraph,
        progress: TaskProgress,
        direct_write_root: Option<&std::path::Path>,
    ) -> Result<TaskPoolResult> {
        let _waiters = self.global_capacity.clear_waiters_on_run_exit();
        // Keep late events from a failed coordinator isolated to its batch.
        let (event_tx, event_rx) = flume::unbounded::<WorkerEvent>();
        let run_started_at = Instant::now();
        let metrics = SchedulerMetrics::default();
        let mut scheduler_trace = SchedulerTraceRecorder::new_for_runner(
            self.config.scheduler_trace,
            run_started_at,
            self.global_capacity.id(),
        );
        scheduler_trace.enable_workload_capture(
            self.config.workload_capture.as_ref(),
            &self.config,
            self.global_capacity.hdiff_decoder_limit(),
        )?;
        scheduler_trace.capture_graph_range(&graph, 0, graph.node_count(), &[], None);
        scheduler_trace.created_range(0, graph.node_count());
        let mut queue = SchedulerQueue::default();
        let mut volume_keys = VolumeKeyCache::default();
        let mut ready_backlog = ReadyBacklog::default();
        let graph_start_started_at = Instant::now();
        let initial_ready = graph.start();
        scheduler_trace.ready_tasks(&initial_ready);
        ready_backlog.extend(initial_ready);
        let initial_graph_time = graph_start_started_at.elapsed();
        let ready_frontier_limit = self.config.ready_frontier_limit();
        let initial_routing_started_at = Instant::now();
        route_ready_tasks(
            &mut queue,
            &mut ready_backlog,
            &mut volume_keys,
            ready_frontier_limit,
            &mut scheduler_trace,
            direct_write_root,
        );
        let initial_routing_time = initial_routing_started_at.elapsed();
        let (initial_volume_cache_hits, initial_volume_cache_misses) = volume_keys.stats();
        debug!(
            graph_nodes = graph.node_count(),
            ready_frontier_limit,
            initial_graph_ms = initial_graph_time.as_millis(),
            initial_routing_ms = initial_routing_time.as_millis(),
            initial_volume_cache_hits,
            initial_volume_cache_misses,
            ready_backlog = ready_backlog.len,
            "task graph initial routing"
        );

        let (sender, finish_rx) = flume::unbounded::<TaskFinish>();
        // Local variables drop in reverse declaration order. Keep this guard
        // alive until the coordinator's own sender has been dropped.
        let _drain_workers = DrainWorkerFinishes(finish_rx.clone());
        let finish_tx = sender;
        let mut in_flight = 0usize;
        let mut first_task_start = None;
        let mut progress = TaskProgressReducer::new(progress);
        let mut outcomes = Vec::new();
        let mut last_heartbeat_at = Instant::now();
        let mut idle_blocking_dispatch_retries = 0usize;

        while graph.has_unresolved() {
            refill_ready_frontier(
                &mut queue,
                &mut ready_backlog,
                &mut volume_keys,
                ready_frontier_limit,
                in_flight,
                &mut scheduler_trace,
                direct_write_root,
            );
            let mut worker_events_handled = 0usize;
            for _ in 0..MAX_WORKER_EVENTS_PER_TICK {
                let Ok(event) = event_rx.try_recv() else {
                    break;
                };
                record_worker_event(&mut progress, &mut outcomes, event);
                worker_events_handled = worker_events_handled.saturating_add(1);
            }
            if worker_events_handled > 0 {
                last_heartbeat_at = Instant::now();
            }

            let mut blocking_pool_busy = false;
            let mut blocking_dispatch_available = true;
            while let Some(scheduled) = queue.pop_next_observed_global(
                &self.config,
                blocking_dispatch_available,
                &self.global_capacity,
                &mut scheduler_trace,
                ready_backlog.len,
            ) {
                if !graph.is_ready(scheduled.node_id) {
                    queue.release_observed(
                        scheduled.node_id,
                        &scheduled.resources,
                        &self.config,
                        &mut scheduler_trace,
                    );
                    continue;
                }

                let mut scheduled = vec![scheduled];
                if super::verify::is_md5_verify_task(&scheduled[0].task) {
                    let capacity = super::verify::md5_verify_batch_capacity();
                    while scheduled.len() < capacity {
                        let Some(next) = queue.pop_md5_verify_batch_member_observed_global(
                            &self.config,
                            &self.global_capacity,
                            &mut scheduler_trace,
                            ready_backlog.len,
                        ) else {
                            break;
                        };
                        if graph.is_ready(next.node_id) {
                            scheduled.push(next);
                        } else {
                            queue.release_observed(
                                next.node_id,
                                &next.resources,
                                &self.config,
                                &mut scheduler_trace,
                            );
                        }
                    }
                }

                let node_ids = scheduled
                    .iter()
                    .map(|scheduled| scheduled.node_id)
                    .collect::<Vec<_>>();
                let task_count = scheduled.len();
                let attempt = if task_count > 1 {
                    self.dispatch_md5_verify_batch(scheduled, finish_tx.clone(), &event_tx)?
                } else {
                    self.dispatch_scheduled(
                        scheduled.pop().expect("single scheduled task missing"),
                        finish_tx.clone(),
                        &event_tx,
                        direct_write_root,
                    )?
                };
                match attempt {
                    DispatchAttempt::Submitted => {
                        for node_id in node_ids {
                            graph.mark_running(node_id)?;
                            scheduler_trace.started(node_id);
                        }
                        in_flight = in_flight.saturating_add(task_count);
                        first_task_start.get_or_insert_with(|| run_started_at.elapsed());
                        idle_blocking_dispatch_retries = 0;
                    }
                    DispatchAttempt::BlockingPoolBusy(scheduled) => {
                        for scheduled in scheduled.into_iter().rev() {
                            queue.restore_front_observed(
                                scheduled,
                                &self.config,
                                &mut scheduler_trace,
                            );
                        }
                        blocking_pool_busy = true;
                        blocking_dispatch_available = false;
                    }
                }
            }

            if !graph.has_unresolved() {
                break;
            }

            if in_flight == 0 {
                if !ready_backlog.is_empty()
                    && route_ready_tasks(
                        &mut queue,
                        &mut ready_backlog,
                        &mut volume_keys,
                        ready_frontier_limit,
                        &mut scheduler_trace,
                        direct_write_root,
                    ) > 0
                {
                    continue;
                }
                if let Some(generation) = self.global_capacity.waiting_generation() {
                    self.global_capacity
                        .wait_for_change(generation, COORDINATOR_POLL_INTERVAL);
                    continue;
                }
                if blocking_pool_busy {
                    idle_blocking_dispatch_retries =
                        idle_blocking_dispatch_retries.saturating_add(1);
                    if idle_blocking_dispatch_retries > MAX_IDLE_BLOCKING_DISPATCH_RETRIES {
                        return Err(Error::Message {
                            context: "Task pool error: ",
                            detail: format!(
                                "compio blocking pool remained full with {} queued task(s); \
                             blocking_pool_limit={} cpu_slots={} blocking_slots={}",
                                queue.queued_len(),
                                self.config.blocking_pool_limit,
                                self.config.cpu_slots,
                                self.config.blocking_slots,
                            ),
                        });
                    }
                    std::thread::sleep(BLOCKING_DISPATCH_RETRY_DELAY);
                    continue;
                }
                return Err(Error::Message { context: "Task pool error: ", detail: format!(
                    "task graph admission deadlock: {} unresolved node(s), {} queued, none in flight",
                    graph.unresolved_count(),
                    queue.queued_len(),
                ) });
            }

            if let Ok(finish) = finish_rx.try_recv() {
                complete_task_batch(
                    finish,
                    &finish_rx,
                    &mut in_flight,
                    &mut queue,
                    &metrics,
                    &mut graph,
                    &event_tx,
                    &mut ready_backlog,
                    &self.config,
                    &mut scheduler_trace,
                )?;
                continue;
            }
            if worker_events_handled == MAX_WORKER_EVENTS_PER_TICK {
                continue;
            }

            match finish_rx.recv_timeout(COORDINATOR_POLL_INTERVAL) {
                Ok(finish) => {
                    complete_task_batch(
                        finish,
                        &finish_rx,
                        &mut in_flight,
                        &mut queue,
                        &metrics,
                        &mut graph,
                        &event_tx,
                        &mut ready_backlog,
                        &self.config,
                        &mut scheduler_trace,
                    )?;
                }
                Err(flume::RecvTimeoutError::Timeout)
                    if last_heartbeat_at.elapsed() >= PROGRESS_HEARTBEAT_INTERVAL =>
                {
                    debug!(
                        unresolved_nodes = graph.unresolved_count(),
                        in_flight_tasks = in_flight,
                        queued_tasks = queue.queued_len(),
                        "task graph still running without a recent progress event"
                    );
                    last_heartbeat_at = Instant::now();
                }
                Err(flume::RecvTimeoutError::Timeout) => {}
                Err(flume::RecvTimeoutError::Disconnected) => {
                    return Err(Error::Message {
                        context: "Task pool error: ",
                        detail: "task finish channel disconnected".to_string(),
                    });
                }
            }
        }

        while let Ok(event) = event_rx.try_recv() {
            record_worker_event(&mut progress, &mut outcomes, event);
        }
        let graph_summary = graph.summary();
        let unsuccessful = graph_summary.failed_nodes + graph_summary.cancelled_nodes;
        progress.finish(
            (unsuccessful != 0)
                .then(|| format!("{unsuccessful} failed or cancelled task node(s)"))
                .as_deref(),
        );
        let mut metrics = metrics.snapshot();
        metrics.graph = graph_summary.clone();
        metrics.initial_graph_time = initial_graph_time;
        metrics.initial_routing_time = initial_routing_time;
        metrics.first_task_start = first_task_start.unwrap_or_default();
        metrics.ready_frontier_limit = ready_frontier_limit;
        metrics.ready_backlog_peak = ready_backlog.peak_len;
        (metrics.volume_cache_hits, metrics.volume_cache_misses) = volume_keys.stats();
        metrics.global_capacity = self.global_capacity.metrics();
        debug!(
            finished_tasks = metrics.finished_tasks,
            graph_nodes = graph_summary.total_nodes,
            graph_pending = graph_summary.pending_nodes,
            graph_ready = graph_summary.ready_nodes,
            graph_running = graph_summary.running_nodes,
            graph_waiting = graph_summary.waiting_nodes,
            graph_succeeded = graph_summary.succeeded_nodes,
            graph_failed = graph_summary.failed_nodes,
            graph_cancelled = graph_summary.cancelled_nodes,
            graph_expansions = graph_summary.dynamic_expansions,
            queue_wait_p50_ms = metrics.queue_wait_p50.as_millis(),
            queue_wait_p95_ms = metrics.queue_wait_p95.as_millis(),
            task_duration_p50_ms = metrics.task_duration_p50.as_millis(),
            task_duration_p95_ms = metrics.task_duration_p95.as_millis(),
            initial_graph_ms = metrics.initial_graph_time.as_millis(),
            initial_routing_ms = metrics.initial_routing_time.as_millis(),
            first_task_start_ms = metrics.first_task_start.as_millis(),
            ready_frontier_limit = metrics.ready_frontier_limit,
            ready_backlog_peak = metrics.ready_backlog_peak,
            volume_cache_hits = metrics.volume_cache_hits,
            volume_cache_misses = metrics.volume_cache_misses,
            volume_count = metrics.volumes.len(),
            "task graph batch metrics"
        );
        Ok(TaskPoolResult {
            outcomes,
            metrics,
            scheduler_trace: scheduler_trace.finish()?,
        })
    }

    fn dispatch_md5_verify_batch(
        &self,
        scheduled: Vec<ScheduledTask>,
        finish_tx: flume::Sender<TaskFinish>,
        event_tx: &flume::Sender<WorkerEvent>,
    ) -> Result<DispatchAttempt> {
        debug_assert!(scheduled.len() >= 2);
        debug_assert!(scheduled
            .iter()
            .all(|scheduled| super::verify::is_md5_verify_task(&scheduled.task)));

        let rejected_path = task_path(&scheduled[0].task);
        let job = Arc::new(Mutex::new(Some(scheduled)));
        let job_for_task = Arc::clone(&job);
        let event_tx = event_tx.clone();
        match self.dispatcher.dispatch_blocking(move || {
            let mut scheduled = job_for_task
                .lock()
                .unwrap()
                .take()
                .expect("dispatched MD5 verify batch missing");
            let started_at = Instant::now();
            let runs = match catch_unwind(AssertUnwindSafe(|| {
                let mut tasks = scheduled
                    .iter_mut()
                    .map(|scheduled| &mut scheduled.task)
                    .collect::<Vec<_>>();
                super::verify::run_md5_verify_batch(&mut tasks, &event_tx)
            })) {
                Ok(runs) => runs,
                Err(_) => (0..scheduled.len())
                    .map(|_| super::verify::Md5VerifyBatchResult {
                        run: TaskRun::failed("MD5 verify batch panicked"),
                        storage_read_bytes: 0,
                    })
                    .collect(),
            };
            let run_time = started_at.elapsed();
            for (scheduled, result) in scheduled.into_iter().zip(runs) {
                let path = task_path(&scheduled.task);
                let queue_wait = scheduled
                    .started_at
                    .saturating_duration_since(scheduled.enqueued_at);
                let _ = finish_tx.send(TaskFinish {
                    global_lease: scheduled.global_lease,
                    node_id: scheduled.node_id,
                    path,
                    resources: scheduled.resources,
                    queue_wait,
                    run_time,
                    observed_storage_read_bytes: Some(result.storage_read_bytes),
                    run: result.run,
                });
            }
        }) {
            Ok(receiver) => {
                drop(receiver);
                Ok(DispatchAttempt::Submitted)
            }
            Err(error) => {
                drop(error);
                let scheduled = job
                    .lock()
                    .unwrap()
                    .take()
                    .expect("rejected MD5 verify batch missing");
                debug!(
                    batch_size = scheduled.len(),
                    first_path = %rejected_path,
                    "MD5 verify batch rejected because blocking pool is full"
                );
                Ok(DispatchAttempt::BlockingPoolBusy(scheduled))
            }
        }
    }

    fn dispatch_scheduled(
        &self,
        scheduled: ScheduledTask,
        finish_tx: flume::Sender<TaskFinish>,
        event_tx: &flume::Sender<WorkerEvent>,
        direct_write_root: Option<&std::path::Path>,
    ) -> Result<DispatchAttempt> {
        // Only final payloads belong to the transaction's direct-write scope.
        let direct_write = direct_write_root.is_some_and(|root| match &scheduled.task {
            Task::SavePatchPlan { work, .. } => work.dest == root,
            Task::ExtractArchiveShard { shard } => shard.work.dest == root,
            Task::ExtractArchiveRepairFile { repair } => repair.work.dest == root,
            Task::ApplyPatchEntry { patch, .. } => patch.plan().install_root == root,
            task => task.final_file().is_some_and(|file| {
                file.target().strip_prefix(root).is_ok_and(|relative| {
                    !crate::is_griffr_private_path(relative)
                        && !crate::is_launcher_metadata_path(&relative.to_string_lossy())
                })
            }),
        });
        let direct_write_root = direct_write_root
            .filter(|_| direct_write)
            .map(std::path::Path::to_path_buf);
        match scheduled.resources.run {
            RunClass::AsyncIo => {
                let rejected_path = task_path(&scheduled.task);
                let event_tx = event_tx.clone();
                let config = self.config.clone();
                match self.dispatcher.dispatch(move || async move {
                    let ScheduledTask {
                        node_id,
                        #[cfg(feature = "hdiff-patch")]
                        mut task,
                        #[cfg(not(feature = "hdiff-patch"))]
                        task,
                        resources,
                        enqueued_at,
                        started_at,
                        global_lease,
                    } = scheduled;
                    #[cfg(feature = "hdiff-patch")]
                    let global_lease = {
                        let mut lease = global_lease;
                        if let Task::DecodeHdiffPatchEntry { retained, .. } = &mut task {
                            if let Some(lease) = &mut lease {
                                lease.bind_hdiff_memory(retained);
                            }
                        }
                        lease
                    };
                    let path = task_path(&task);
                    let queue_wait = started_at.saturating_duration_since(enqueued_at);
                    let run = match AssertUnwindSafe(run_async_task(
                        task,
                        config.max_retries,
                        config.download_progress_buffer_bytes,
                        &config.user_agent,
                        &event_tx,
                        direct_write_root.as_deref(),
                    ))
                    .catch_unwind()
                    .await
                    {
                        Ok(run) => run,
                        Err(_) => TaskRun::failed("task run panicked"),
                    };
                    let _ = finish_tx.send(TaskFinish {
                        global_lease,
                        node_id,
                        path,
                        resources,
                        queue_wait,
                        run_time: started_at.elapsed(),
                        observed_storage_read_bytes: None,
                        run,
                    });
                }) {
                    Ok(receiver) => {
                        drop(receiver);
                        Ok(DispatchAttempt::Submitted)
                    }
                    Err(error) => {
                        drop(error);
                        Err(Error::Message {
                            context: "Task pool error: ",
                            detail: format!(
                                "Failed to dispatch async I/O task for {rejected_path}: all dispatcher runtimes stopped"
                            ),
                        })
                    }
                }
            }
            RunClass::Cpu | RunClass::Blocking => {
                // dispatch_blocking can reject while its pool is full. Keep the
                // task outside the closure so the coordinator can restore it.
                let job = Arc::new(Mutex::new(Some(scheduled)));
                let job_for_task = Arc::clone(&job);
                let event_tx = event_tx.clone();
                let config = self.config.clone();
                match self.dispatcher.dispatch_blocking(move || {
                    let scheduled = job_for_task
                        .lock()
                        .unwrap()
                        .take()
                        .expect("dispatched blocking task missing");
                    let ScheduledTask {
                        node_id,
                        task,
                        resources,
                        enqueued_at,
                        started_at,
                        global_lease,
                    } = scheduled;
                    let path = task_path(&task);
                    let queue_wait = started_at.saturating_duration_since(enqueued_at);
                    let mut observed_storage_read_bytes = None;
                    let run = match catch_unwind(AssertUnwindSafe(|| {
                        run_blocking_task(
                            task,
                            config.max_retries,
                            config.extraction_progress_buffer_bytes,
                            config.extract_shards,
                            &event_tx,
                            &mut observed_storage_read_bytes,
                            direct_write_root.as_deref(),
                        )
                    })) {
                        Ok(run) => run,
                        Err(_) => TaskRun::failed("task run panicked"),
                    };
                    let _ = finish_tx.send(TaskFinish {
                        global_lease,
                        node_id,
                        path,
                        resources,
                        queue_wait,
                        run_time: started_at.elapsed(),
                        observed_storage_read_bytes,
                        run,
                    });
                }) {
                    Ok(receiver) => {
                        drop(receiver);
                        Ok(DispatchAttempt::Submitted)
                    }
                    Err(error) => {
                        drop(error);
                        let scheduled = job
                            .lock()
                            .unwrap()
                            .take()
                            .expect("rejected blocking task missing");
                        Ok(DispatchAttempt::BlockingPoolBusy(vec![scheduled]))
                    }
                }
            }
        }
    }
}

fn validate_config(config: &TaskPoolConfig) -> Result<()> {
    for (name, value) in [
        ("dispatcher_threads", config.dispatcher_threads),
        ("network_slots", config.network_slots),
        ("cpu_slots", config.cpu_slots),
        ("blocking_slots", config.blocking_slots),
        ("blocking_pool_limit", config.blocking_pool_limit),
        ("extract_slots", config.extract_slots),
        ("reuse_queue_limit", config.reuse_queue_limit),
    ] {
        if value == 0 {
            return Err(Error::Message {
                context: "Task pool error: ",
                detail: format!("{name} must be non-zero"),
            });
        }
    }
    let admitted_blocking = config.cpu_slots.saturating_add(config.blocking_slots);
    let required_blocking_pool =
        admitted_blocking.saturating_add(super::types::BLOCKING_POOL_INTERNAL_RESERVE);
    if config.blocking_pool_limit < required_blocking_pool {
        return Err(Error::Message {
            context: "Task pool error: ",
            detail: format!(
            "blocking_pool_limit ({}) must cover cpu_slots + blocking_slots ({admitted_blocking}) \
             plus {} reserved compio fallback lanes (minimum {required_blocking_pool})",
            config.blocking_pool_limit,
            super::types::BLOCKING_POOL_INTERNAL_RESERVE,
        ),
        });
    }
    Ok(())
}

pub fn run_task_graph_with_progress(
    graph: TaskGraph,
    config: TaskPoolConfig,
    progress: TaskProgress,
) -> Result<TaskPoolResult> {
    let mut runner = TaskPoolRunner::new(config)?;
    runner.run_graph(graph, progress)
}

pub fn run_task_graph(graph: TaskGraph, config: TaskPoolConfig) -> Result<TaskPoolResult> {
    run_task_graph_with_progress(graph, config, TaskProgress::disabled())
}

pub fn run_tasks_with_progress(
    root_tasks: Vec<Task>,
    config: TaskPoolConfig,
    progress: TaskProgress,
) -> Result<TaskPoolResult> {
    run_task_graph_with_progress(TaskGraph::from_tasks(root_tasks), config, progress)
}

pub fn run_tasks(root_tasks: Vec<Task>, config: TaskPoolConfig) -> Result<TaskPoolResult> {
    run_tasks_with_progress(root_tasks, config, TaskProgress::disabled())
}

fn refill_ready_frontier(
    queue: &mut SchedulerQueue,
    ready: &mut ReadyBacklog,
    volume_keys: &mut VolumeKeyCache,
    frontier_limit: usize,
    in_flight: usize,
    scheduler_trace: &mut SchedulerTraceRecorder,
    direct_write_root: Option<&std::path::Path>,
) -> usize {
    let routed = queue.queued_len().saturating_add(in_flight);
    route_ready_tasks(
        queue,
        ready,
        volume_keys,
        frontier_limit.saturating_sub(routed),
        scheduler_trace,
        direct_write_root,
    )
}

fn route_ready_tasks(
    queue: &mut SchedulerQueue,
    ready: &mut ReadyBacklog,
    volume_keys: &mut VolumeKeyCache,
    max_tasks: usize,
    scheduler_trace: &mut SchedulerTraceRecorder,
    direct_write_root: Option<&std::path::Path>,
) -> usize {
    let mut routed = 0usize;
    while routed < max_tasks {
        let Some(ready) = ready.pop() else {
            break;
        };
        let resources = task_resources_cached(&ready.task, volume_keys, direct_write_root);
        let priority = if ready.dag_hint.uses_continuation_lane() {
            TaskPriority::Continuation
        } else {
            TaskPriority::Bulk
        };
        scheduler_trace.routed(ready.id, priority, &resources);
        queue.push(ready.id, ready.task, resources, priority);
        routed = routed.saturating_add(1);
    }
    routed
}

#[cfg(test)]
mod frontier_tests {
    use super::*;
    use crate::task_pool::{Task, TaskGraph};
    use std::path::PathBuf;

    #[test]
    fn coordinator_exit_drains_dispatched_workers_before_return() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let completed = Arc::new(AtomicBool::new(false));
        let worker_completed = completed.clone();
        let runner = TaskPoolRunner::new(TaskPoolConfig::default()).unwrap();
        {
            let (sender, receiver) = flume::unbounded::<TaskFinish>();
            let _drain = DrainWorkerFinishes(receiver);
            let finish_tx = sender;
            let worker_tx = finish_tx.clone();
            let dispatched = runner.dispatcher.dispatch_blocking(move || {
                std::thread::sleep(Duration::from_millis(20));
                worker_completed.store(true, Ordering::Release);
                drop(worker_tx);
            });
            assert!(dispatched.is_ok());
            // Simulate an error before the worker has emitted a finish.
        }
        assert!(completed.load(Ordering::Acquire));
    }

    fn verify_task(path: PathBuf) -> Task {
        Task::Verify {
            logical_path: path.display().to_string(),
            path,
            expected_hash: "00".repeat(16).into(),
            expected_size: Some(1),
            on_fail: None,
        }
    }

    #[test]
    fn typed_dag_hints_preserve_ready_backlog_lane_order() {
        use crate::task_pool::graph::{DagHint, ReadyTask, TaskOrigin};
        use crate::task_pool::NodeId;

        let temp = tempfile::tempdir().unwrap();
        let mut backlog = ReadyBacklog::default();
        backlog.extend(vec![
            ReadyTask {
                id: NodeId::from_index(0),
                task: verify_task(temp.path().join("bulk.bin")),
                dag_hint: DagHint::new(TaskOrigin::Root, 0),
            },
            ReadyTask {
                id: NodeId::from_index(1),
                task: verify_task(temp.path().join("dynamic.bin")),
                dag_hint: DagHint::new(TaskOrigin::DynamicExpansion, 1),
            },
            ReadyTask {
                id: NodeId::from_index(2),
                task: verify_task(temp.path().join("continuation.bin")),
                dag_hint: DagHint::new(TaskOrigin::Continuation, 0),
            },
        ]);

        assert_eq!(backlog.pop().unwrap().id, NodeId::from_index(1));
        assert_eq!(backlog.pop().unwrap().id, NodeId::from_index(2));
        assert_eq!(backlog.pop().unwrap().id, NodeId::from_index(0));
    }

    #[test]
    fn ready_frontier_routes_only_the_requested_window() {
        let temp = tempfile::tempdir().unwrap();
        let mut backlog = ReadyBacklog::default();
        let tasks = (0..300)
            .map(|index| verify_task(temp.path().join(format!("{index}.bin"))))
            .collect();
        let mut graph = TaskGraph::from_tasks(tasks);
        backlog.extend(graph.start());
        let mut queue = SchedulerQueue::default();
        let mut volumes = VolumeKeyCache::default();

        let mut trace = SchedulerTraceRecorder::new(false, Instant::now());
        let routed = route_ready_tasks(
            &mut queue,
            &mut backlog,
            &mut volumes,
            256,
            &mut trace,
            None,
        );

        assert_eq!(routed, 256);
        assert_eq!(queue.queued_len(), 256);
        assert_eq!(backlog.len, 44);
        assert_eq!(volumes.stats(), (255, 1));
    }

    #[test]
    fn ready_backlog_round_robins_run_classes() {
        let mut backlog = ReadyBacklog::default();
        let mut graph = TaskGraph::from_tasks(vec![
            verify_task(PathBuf::from("cpu.bin")),
            Task::VerifyMetadata {
                path: PathBuf::from("blocking"),
                logical_path: "blocking".to_string(),
                expected_hash: crate::ContentHash::md5("00000000000000000000000000000000").unwrap(),
                expected_size: 0,
                on_fail: None,
            },
            Task::ApplyDeleteManifest {
                install_root: PathBuf::from("async"),
            },
        ]);
        backlog.extend(graph.start());

        assert_eq!(run_class(&backlog.pop().unwrap().task), RunClass::AsyncIo);
        assert_eq!(run_class(&backlog.pop().unwrap().task), RunClass::Cpu);
        assert_eq!(run_class(&backlog.pop().unwrap().task), RunClass::Blocking);
        assert_eq!(
            run_class(&Task::ApplyExtractedVfsPatchManifest {
                install_root: PathBuf::from("patch-root"),
            }),
            RunClass::Cpu
        );
    }
}

#[cfg(test)]
mod progress_tests;

#[cfg(test)]
mod admission_config_tests {
    use super::validate_config;
    use crate::task_pool::types::BLOCKING_POOL_INTERNAL_RESERVE;
    use crate::task_pool::TaskPoolConfig;

    #[test]
    fn runner_group_reuses_one_dispatcher() {
        let mut dispatcher_config = TaskPoolConfig::default();
        dispatcher_config.fit_blocking_pool_for_runners(2);
        let group = super::TaskPoolRunnerGroup::new(dispatcher_config).unwrap();
        let runner_config = TaskPoolConfig::default();
        let first = group.runner(runner_config.clone()).unwrap();
        let second = group.runner(runner_config).unwrap();

        assert!(std::sync::Arc::ptr_eq(
            &first.dispatcher,
            &second.dispatcher
        ));
    }

    #[test]
    fn runner_group_rejects_runner_larger_than_its_shared_pool() {
        let mut dispatcher_config = TaskPoolConfig {
            cpu_slots: 1,
            blocking_slots: 2,
            ..TaskPoolConfig::default()
        };
        dispatcher_config.fit_blocking_pool();
        let group = super::TaskPoolRunnerGroup::new(dispatcher_config).unwrap();

        let runner_config = TaskPoolConfig {
            cpu_slots: 12,
            blocking_slots: 8,
            ..TaskPoolConfig::default()
        };
        assert!(group.runner(runner_config).is_err());
    }

    #[test]
    fn blocking_pool_limit_reserves_compio_fallback_capacity() {
        let mut config = TaskPoolConfig::default();
        config.blocking_pool_limit = config
            .cpu_slots
            .saturating_add(config.blocking_slots)
            .saturating_add(BLOCKING_POOL_INTERNAL_RESERVE)
            .saturating_sub(1);

        let error = validate_config(&config).unwrap_err().to_string();
        assert!(error.contains("reserved compio fallback lanes"));
    }
}

#[cfg(test)]
mod observatory_tests {
    use super::*;
    use crate::task_pool::graph::GraphExpansion;
    use crate::task_pool::{
        ResourceOccupancyAction, SchedulerCompletion, SchedulerTrace, SchedulerTraceEventKind,
        TaskGraphBuilder,
    };
    use std::path::PathBuf;

    fn delete_manifest_task(path: PathBuf) -> Task {
        Task::ApplyDeleteManifest { install_root: path }
    }

    fn blocking_task(path: PathBuf) -> Task {
        Task::VerifyMetadata {
            path,
            logical_path: "blocking".to_string(),
            expected_hash: crate::ContentHash::md5("00000000000000000000000000000000").unwrap(),
            expected_size: 0,
            on_fail: None,
        }
    }

    fn traced_config() -> TaskPoolConfig {
        TaskPoolConfig::default().with_scheduler_trace(true)
    }

    fn prepare_paths(temp: &tempfile::TempDir, count: usize) -> Vec<PathBuf> {
        (0..count)
            .map(|index| {
                let path = temp.path().join(format!("node-{index}"));
                std::fs::create_dir_all(&path).unwrap();
                path
            })
            .collect()
    }

    fn event_position(
        trace: &SchedulerTrace,
        predicate: impl Fn(&SchedulerTraceEventKind) -> bool,
    ) -> usize {
        trace
            .events
            .iter()
            .position(|event| predicate(&event.kind))
            .expect("expected trace event")
    }

    fn assert_dependency_finishes_before_ready(
        trace: &SchedulerTrace,
        dependency: usize,
        dependent: usize,
    ) {
        let finished = event_position(
            trace,
            |kind| matches!(kind, SchedulerTraceEventKind::Finished { node_id, .. } if *node_id == dependency),
        );
        let ready = event_position(
            trace,
            |kind| matches!(kind, SchedulerTraceEventKind::Ready { node_id, .. } if *node_id == dependent),
        );
        assert!(finished < ready);
    }

    #[test]
    fn traced_chain_records_lifecycle_and_resource_occupancy() {
        let temp = tempfile::tempdir().unwrap();
        let paths = prepare_paths(&temp, 3);

        let mut builder = TaskGraphBuilder::new();
        let first = builder.add_root(delete_manifest_task(paths[0].clone()));
        let second = builder
            .add_task(delete_manifest_task(paths[1].clone()), [first])
            .unwrap();
        builder
            .add_task(delete_manifest_task(paths[2].clone()), [second])
            .unwrap();

        let result = run_task_graph(builder.build(), traced_config()).unwrap();
        assert_eq!(result.metrics.graph.succeeded_nodes, 3);
        let trace = result.scheduler_trace.expect("trace enabled");

        for node_id in 0..3 {
            let mut created = false;
            let mut ready = false;
            let mut routed = false;
            let mut admitted = false;
            let mut started = false;
            let mut finished = false;
            for event in &trace.events {
                match &event.kind {
                    SchedulerTraceEventKind::Created { node_id: id } if *id == node_id => {
                        created = true;
                    }
                    SchedulerTraceEventKind::Ready { node_id: id, .. } if *id == node_id => {
                        assert!(created);
                        ready = true;
                    }
                    SchedulerTraceEventKind::Routed {
                        node_id: id,
                        demand,
                        ..
                    } if *id == node_id => {
                        assert!(ready);
                        assert_eq!(demand.network_class, None);
                        assert_eq!(demand.metadata_volumes.len(), 1);
                        assert_eq!(demand.mutation_paths.len(), 1);
                        routed = true;
                    }
                    SchedulerTraceEventKind::Admitted { node_id: id, .. } if *id == node_id => {
                        assert!(routed);
                        admitted = true;
                    }
                    SchedulerTraceEventKind::Started { node_id: id } if *id == node_id => {
                        assert!(admitted);
                        started = true;
                    }
                    SchedulerTraceEventKind::Finished { node_id: id, .. } if *id == node_id => {
                        assert!(started);
                        finished = true;
                    }
                    _ => {}
                }
            }
            assert!(created && ready && routed && admitted && started && finished);
        }

        assert_dependency_finishes_before_ready(&trace, 0, 1);
        assert_dependency_finishes_before_ready(&trace, 1, 2);
        assert!(trace.events.iter().any(|event| matches!(
            &event.kind,
            SchedulerTraceEventKind::Occupancy {
                action: ResourceOccupancyAction::Acquire,
                occupancy,
                ..
            } if occupancy.mutation_paths_used >= 1
                && occupancy.volumes.iter().any(|volume| volume.metadata_used >= 1)
        )));
        let final_release = trace
            .events
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                SchedulerTraceEventKind::Occupancy {
                    action: ResourceOccupancyAction::Release,
                    occupancy,
                    ..
                } => Some(occupancy),
                _ => None,
            });
        let final_release = final_release.expect("finished task must release resources");
        assert_eq!(final_release.cpu_used, 0);
        assert_eq!(final_release.network_used, 0);
        assert_eq!(final_release.blocking_used, 0);
        assert_eq!(final_release.extract_used, 0);
        assert_eq!(final_release.mutation_paths_used, 0);
        assert!(final_release.storage_reserved_bytes.is_empty());
        assert!(final_release.volumes.is_empty());
    }

    #[test]
    fn m5_capture_path_keeps_existing_run_and_uses_unique_sibling() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("capture.ndjson");
        std::fs::write(&base, "existing").unwrap();
        let sibling = observatory::unique_capture_path(&base, 42);
        assert_eq!(sibling, temp.path().join("capture.run-42.ndjson"));
        assert_eq!(std::fs::read_to_string(base).unwrap(), "existing");
    }

    #[test]
    fn m5_streaming_capture_round_trips_through_validate_compact_and_replay() {
        use crate::task_pool::{
            replay_workload, validate_workload_trace, CompactWorkload, ReplayPolicy,
            WorkloadCaptureConfig, WorkloadTrace,
        };

        let temp = tempfile::tempdir().unwrap();
        let paths = prepare_paths(&temp, 3);
        let trace_path = temp.path().join("synthetic-chain.ndjson");

        let mut builder = TaskGraphBuilder::new();
        let first = builder.add_root(delete_manifest_task(paths[0].clone()));
        let second = builder
            .add_task(delete_manifest_task(paths[1].clone()), [first])
            .unwrap();
        builder
            .add_task(delete_manifest_task(paths[2].clone()), [second])
            .unwrap();

        let config = TaskPoolConfig {
            workload_capture: Some(
                WorkloadCaptureConfig::streaming_strict(&trace_path, "synthetic-source-tree")
                    .with_workload_kind("synthetic-chain"),
            ),
            ..TaskPoolConfig::default()
        };
        let result = run_task_graph(builder.build(), config).unwrap();
        assert!(
            result.scheduler_trace.is_none(),
            "M5 capture must not enable the M1 Vec trace"
        );

        let trace = WorkloadTrace::from_path(&trace_path).unwrap();
        let report = validate_workload_trace(&trace).unwrap();
        assert!(report.replay_authority);
        let compact = CompactWorkload::from_trace(&trace).unwrap();
        assert_eq!(compact.nodes.len(), 3);
        let first = replay_workload(&compact, ReplayPolicy::CurrentProduction).unwrap();
        let second = replay_workload(&compact, ReplayPolicy::CurrentProduction).unwrap();
        assert_eq!(first.summary, second.summary);
        assert_eq!(first.summary.completed_work_units, 3);

        let raw = std::fs::read_to_string(&trace_path).unwrap();
        assert!(!raw.contains(temp.path().to_string_lossy().as_ref()));
        assert!(raw.contains("path#"));
        assert!(raw.contains("\"record\":\"footer\""));
    }

    #[test]
    fn synthetic_long_chain_preserves_dependency_order() {
        let temp = tempfile::tempdir().unwrap();
        let paths = prepare_paths(&temp, 5);
        let mut builder = TaskGraphBuilder::new();
        let mut previous = builder.add_root(delete_manifest_task(paths[0].clone()));
        for path in paths.iter().skip(1) {
            previous = builder
                .add_task(delete_manifest_task(path.clone()), [previous])
                .unwrap();
        }

        let result = run_task_graph(builder.build(), traced_config()).unwrap();
        let trace = result.scheduler_trace.unwrap();
        assert_eq!(trace.aggregate().finished, 5);
        for node in 1..5 {
            assert_dependency_finishes_before_ready(&trace, node - 1, node);
        }
    }

    #[test]
    fn synthetic_wide_fan_out_records_frontier() {
        let temp = tempfile::tempdir().unwrap();
        let paths = prepare_paths(&temp, 5);
        let mut builder = TaskGraphBuilder::new();
        let root = builder.add_root(delete_manifest_task(paths[0].clone()));
        for path in paths.iter().skip(1) {
            builder
                .add_task(delete_manifest_task(path.clone()), [root])
                .unwrap();
        }

        let result = run_task_graph(builder.build(), traced_config()).unwrap();
        let trace = result.scheduler_trace.unwrap();
        let aggregate = trace.aggregate();
        assert_eq!(aggregate.created, 5);
        assert_eq!(aggregate.finished, 5);
        for child in 1..5 {
            assert_dependency_finishes_before_ready(&trace, 0, child);
        }
        assert!(aggregate.max_ready_frontier_len >= 4);
    }

    #[test]
    fn synthetic_diamond_waits_for_both_parents() {
        let temp = tempfile::tempdir().unwrap();
        let paths = prepare_paths(&temp, 4);
        let mut builder = TaskGraphBuilder::new();
        let a = builder.add_root(delete_manifest_task(paths[0].clone()));
        let b = builder
            .add_task(delete_manifest_task(paths[1].clone()), [a])
            .unwrap();
        let c = builder
            .add_task(delete_manifest_task(paths[2].clone()), [a])
            .unwrap();
        builder
            .add_task(delete_manifest_task(paths[3].clone()), [b, c])
            .unwrap();

        let result = run_task_graph(builder.build(), traced_config()).unwrap();
        let trace = result.scheduler_trace.unwrap();
        assert_dependency_finishes_before_ready(&trace, 0, 1);
        assert_dependency_finishes_before_ready(&trace, 0, 2);
        assert_dependency_finishes_before_ready(&trace, 1, 3);
        assert_dependency_finishes_before_ready(&trace, 2, 3);
    }

    #[test]
    fn synthetic_critical_chain_plus_bulk_is_measurement_only_baseline() {
        let temp = tempfile::tempdir().unwrap();
        let paths = prepare_paths(&temp, 104);
        let mut builder = TaskGraphBuilder::new();
        let a = builder.add_root(delete_manifest_task(paths[0].clone()));
        let b = builder
            .add_task(delete_manifest_task(paths[1].clone()), [a])
            .unwrap();
        let c = builder
            .add_task(delete_manifest_task(paths[2].clone()), [b])
            .unwrap();
        builder
            .add_task(delete_manifest_task(paths[3].clone()), [c])
            .unwrap();
        for path in paths.iter().skip(4) {
            builder.add_root(delete_manifest_task(path.clone()));
        }

        let result = run_task_graph(builder.build(), traced_config()).unwrap();
        let trace = result.scheduler_trace.unwrap();
        let aggregate = trace.aggregate();
        assert_eq!(aggregate.created, 104);
        assert_eq!(aggregate.finished, 104);
        assert!(aggregate.max_ready_frontier_len >= 101);
        assert_eq!(aggregate.decisions, 104);
        assert_eq!(
            aggregate.selected_candidate_indices.values().sum::<u64>(),
            aggregate.decisions
        );
        assert_dependency_finishes_before_ready(&trace, 0, 1);
        assert_dependency_finishes_before_ready(&trace, 1, 2);
        assert_dependency_finishes_before_ready(&trace, 2, 3);
    }

    #[test]
    fn synthetic_dynamic_expansion_traces_inserted_nodes_without_unlocking_child_early() {
        let temp = tempfile::tempdir().unwrap();
        let paths = prepare_paths(&temp, 5);
        let config = traced_config();
        let mut graph = TaskGraph::from_tasks(vec![delete_manifest_task(paths[0].clone())]);
        let started_at = Instant::now();
        let mut trace = SchedulerTraceRecorder::new(true, started_at);
        trace.created_range(0, graph.node_count());
        let initial_ready = graph.start();
        trace.ready_tasks(&initial_ready);
        let mut backlog = ReadyBacklog::default();
        backlog.extend(initial_ready);
        let mut queue = SchedulerQueue::default();
        let mut volumes = VolumeKeyCache::default();
        assert_eq!(
            route_ready_tasks(&mut queue, &mut backlog, &mut volumes, 1, &mut trace, None),
            1
        );
        let scheduled = queue
            .pop_next_observed(&config, true, &mut trace, backlog.len)
            .unwrap();
        graph.mark_running(scheduled.node_id).unwrap();
        trace.started(scheduled.node_id);

        let mut expansion = GraphExpansion::new();
        let b = expansion.add_root(delete_manifest_task(paths[1].clone()));
        expansion
            .add_task(delete_manifest_task(paths[2].clone()), [b])
            .unwrap();
        expansion.add_root(delete_manifest_task(paths[3].clone()));
        expansion.add_root(delete_manifest_task(paths[4].clone()));

        let (event_tx, _event_rx) = flume::unbounded();
        let metrics = SchedulerMetrics::default();
        let mut in_flight = 1;
        complete_task(
            TaskFinish {
                global_lease: scheduled.global_lease,
                node_id: scheduled.node_id,
                path: paths[0].display().to_string(),
                resources: scheduled.resources,
                queue_wait: Duration::ZERO,
                run_time: Duration::from_nanos(1),
                observed_storage_read_bytes: None,
                run: TaskRun::expand(expansion),
            },
            &mut in_flight,
            &mut queue,
            &metrics,
            &mut graph,
            &event_tx,
            &mut backlog,
            &config,
            &mut trace,
        )
        .unwrap();

        assert_eq!(graph.node_count(), 5);
        assert_eq!(in_flight, 0);
        assert_eq!(
            backlog.len, 3,
            "B and two bulk roots become ready; C waits for B"
        );
        assert_eq!(
            route_ready_tasks(&mut queue, &mut backlog, &mut volumes, 8, &mut trace, None),
            3
        );
        let trace = trace.finish().unwrap().unwrap();
        let aggregate = trace.aggregate();
        assert_eq!(aggregate.created, 5);
        assert_eq!(aggregate.ready, 4);
        assert_eq!(aggregate.routed, 4);
        assert!(trace.events.iter().any(|event| matches!(
            event.kind,
            SchedulerTraceEventKind::Finished {
                node_id: 0,
                completion: SchedulerCompletion::Expanded,
                ..
            }
        )));
        assert!(!trace.events.iter().any(|event| matches!(
            event.kind,
            SchedulerTraceEventKind::Ready { node_id: 2, .. }
        )));
    }

    #[test]
    fn tracing_preserves_failed_descendant_cancellation() {
        let temp = tempfile::tempdir().unwrap();
        let paths = prepare_paths(&temp, 2);
        let config = traced_config();
        let mut builder = TaskGraphBuilder::new();
        let root = builder.add_root(blocking_task(paths[0].clone()));
        builder
            .add_task(delete_manifest_task(paths[1].clone()), [root])
            .unwrap();
        let mut graph = builder.build();
        let mut trace = SchedulerTraceRecorder::new(true, Instant::now());
        trace.created_range(0, graph.node_count());
        let ready = graph.start();
        trace.ready_tasks(&ready);
        let mut backlog = ReadyBacklog::default();
        backlog.extend(ready);
        let mut queue = SchedulerQueue::default();
        let mut volumes = VolumeKeyCache::default();
        route_ready_tasks(&mut queue, &mut backlog, &mut volumes, 1, &mut trace, None);
        let authority = global_capacity::GlobalCapacityAuthority::new(&config);
        let runner = authority.register();
        let scheduled = queue
            .pop_next_observed_global(&config, true, &runner, &mut trace, backlog.len)
            .unwrap();
        assert_eq!(authority.snapshot().0.blocking, 1);
        graph.mark_running(scheduled.node_id).unwrap();
        trace.started(scheduled.node_id);

        let (event_tx, _event_rx) = flume::unbounded();
        let mut in_flight = 1;
        complete_task(
            TaskFinish {
                global_lease: scheduled.global_lease,
                node_id: scheduled.node_id,
                path: paths[0].display().to_string(),
                resources: scheduled.resources,
                queue_wait: Duration::ZERO,
                run_time: Duration::from_nanos(1),
                observed_storage_read_bytes: None,
                run: TaskRun::failed("synthetic failure"),
            },
            &mut in_flight,
            &mut queue,
            &SchedulerMetrics::default(),
            &mut graph,
            &event_tx,
            &mut backlog,
            &config,
            &mut trace,
        )
        .unwrap();
        assert_eq!(authority.snapshot().0.blocking, 0);

        let summary = graph.summary();
        assert_eq!(summary.failed_nodes, 1);
        assert_eq!(summary.cancelled_nodes, 1);
        assert!(backlog.is_empty());
        let trace = trace.finish().unwrap().unwrap();
        assert!(!trace.events.iter().any(|event| matches!(
            event.kind,
            SchedulerTraceEventKind::Ready { node_id: 1, .. }
                | SchedulerTraceEventKind::Started { node_id: 1 }
        )));
    }
    #[test]
    fn global_capacity_releases_before_graph_finish_error() {
        let temp = tempfile::tempdir().unwrap();
        let paths = prepare_paths(&temp, 2);
        let config = traced_config();
        let mut graph = TaskGraph::from_tasks(vec![blocking_task(paths[0].clone())]);
        let mut trace = SchedulerTraceRecorder::new(true, Instant::now());
        trace.created_range(0, graph.node_count());
        let ready = graph.start();
        trace.ready_tasks(&ready);
        let mut backlog = ReadyBacklog::default();
        backlog.extend(ready);
        let mut queue = SchedulerQueue::default();
        let mut volumes = VolumeKeyCache::default();
        route_ready_tasks(&mut queue, &mut backlog, &mut volumes, 1, &mut trace, None);
        let authority = global_capacity::GlobalCapacityAuthority::new(&config);
        let runner = authority.register();
        let scheduled = queue
            .pop_next_observed_global(&config, true, &runner, &mut trace, backlog.len)
            .unwrap();
        assert_eq!(authority.snapshot().0.blocking, 1);

        // Deliberately leave the node in Ready instead of Running. complete_task
        // releases local and global admission before graph.finish(), so even a
        // graph/dynamic-completion error cannot leak command-wide capacity.
        let mut expansion = GraphExpansion::new();
        expansion.add_root(delete_manifest_task(paths[1].clone()));
        let (event_tx, _event_rx) = flume::unbounded();
        let mut in_flight = 1;
        let error = complete_task(
            TaskFinish {
                global_lease: scheduled.global_lease,
                node_id: scheduled.node_id,
                path: paths[0].display().to_string(),
                resources: scheduled.resources,
                queue_wait: Duration::ZERO,
                run_time: Duration::from_nanos(1),
                observed_storage_read_bytes: None,
                run: TaskRun::expand(expansion),
            },
            &mut in_flight,
            &mut queue,
            &SchedulerMetrics::default(),
            &mut graph,
            &event_tx,
            &mut backlog,
            &config,
            &mut trace,
        )
        .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(authority.snapshot().0.blocking, 0);
        assert_eq!(in_flight, 0);
    }
}
