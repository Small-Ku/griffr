mod archive_plan;
mod blocking_buffer;
pub mod download;
pub(crate) mod download_write;
pub(crate) mod fs_ops;
pub mod graph;
mod runner;
pub mod scheduler;
pub mod types;
pub(crate) mod verify;
pub mod workload;

pub use archive_plan::{plan_archive_groups, ArchiveGroup};
pub use download::{download_and_discard, StreamingDownloadReport};
pub use fs_ops::apply_update_delete_paths;
pub use graph::{NodeId, NodeState, TaskGraph, TaskGraphBuilder, TaskGraphSummary};
pub use scheduler::{
    run_task_graph, run_task_graph_with_progress, run_tasks, run_tasks_with_progress,
};
/// Return the stable physical-volume identity used by scheduler admission.
pub fn storage_volume_key(path: impl AsRef<std::path::Path>) -> String {
    fs_ops::storage_volume_group_key(path.as_ref())
}
pub use types::{
    archive_expected_files, AdmissionBlockReason, ArchiveAction, ArchivePart, ArchiveRangePriority,
    ArchiveRetention, ArchiveSource, DownloadResumeState, FileEnsureTask, FinalFileRef,
    GlobalCapacityMetrics, ResourceOccupancy, ResourceOccupancyAction, SchedulerCompletion,
    SchedulerDecision, SchedulerNetworkClass, SchedulerResourceDemand, SchedulerRunClass,
    SchedulerTaskPriority, SchedulerTrace, SchedulerTraceEvent, SchedulerTraceEventKind,
    ServiceEstimate, StorageReservationDemand, Task, TaskOutcome, TaskPoolConfig, TaskPoolMetrics,
    TaskPoolResult, TaskPoolRunner, TaskPoolRunnerGroup, TaskProgress, TransferClass,
    VolumeIoPolicy, VolumeResourceOccupancy, VolumeStreamingMode, VolumeTaskMetrics,
    DEFAULT_PROGRESS_BUFFER_BYTES, DEFAULT_REUSE_QUEUE_LIMIT, DEFAULT_VOLUME_METADATA_LIMIT,
    DEFAULT_VOLUME_READ_LIMIT, DEFAULT_VOLUME_STREAMING_MODE,
    DEFAULT_VOLUME_STREAMING_PRESSURE_LIMIT, DEFAULT_VOLUME_WRITE_LIMIT,
    SCHEDULER_TRACE_SCHEMA_VERSION,
};
pub use workload::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallPayloadWriteMode {
    Staged,
    Direct,
}

pub(crate) struct TaskPoolExecutionOptions<'a> {
    pub config: TaskPoolConfig,
    pub direct_write_root: Option<&'a std::path::Path>,
}

pub(crate) fn run_with_optional_task_pool(
    tasks: Vec<Task>,
    progress: TaskProgress,
    caller_runner: Option<&mut TaskPoolRunner>,
    options: TaskPoolExecutionOptions<'_>,
) -> crate::error::Result<TaskPoolResult> {
    match caller_runner {
        Some(runner) => match options.direct_write_root {
            Some(root) => runner.run_install_files(tasks, progress, root),
            None => runner.run_batch(tasks, progress),
        },
        None => match options.direct_write_root {
            Some(root) => {
                let mut runner = TaskPoolRunner::new(options.config)?;
                runner.run_install_files(tasks, progress, root)
            }
            None => run_tasks_with_progress(tasks, options.config, progress),
        },
    }
}

#[cfg(test)]
#[path = "test/mod.rs"]
mod test;
