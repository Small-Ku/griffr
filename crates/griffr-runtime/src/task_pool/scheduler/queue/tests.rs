use super::{AdmissionSnapshot, ResourceState, SchedulerQueue};
use crate::task_pool::scheduler::observatory::SchedulerTraceRecorder;
use crate::task_pool::scheduler::routing::{ResourceRequest, RunClass};
use crate::task_pool::scheduler::TaskPriority;
use crate::task_pool::{
    AdmissionBlockReason, NodeId, SchedulerTraceEventKind, Task, TaskPoolConfig, VolumeIoPolicy,
    VolumeStreamingMode,
};
use crate::ContentHash;
use std::path::PathBuf;
use std::time::Instant;

fn task(name: &str) -> Task {
    Task::ApplyDeleteManifest {
        install_root: PathBuf::from(name),
    }
}

fn md5_verify(name: &str) -> Task {
    Task::Verify {
        path: PathBuf::from(name),
        logical_path: name.to_string(),
        expected_hash: ContentHash::Md5("00".repeat(16)),
        expected_size: Some(1),
        on_fail: None,
    }
}

fn resources(volume: &str) -> ResourceRequest {
    ResourceRequest {
        run: RunClass::Blocking,
        write_volumes: vec![volume.to_string()],
        ..ResourceRequest::default()
    }
}

fn read(volume: &str) -> ResourceRequest {
    ResourceRequest {
        run: RunClass::AsyncIo,
        read_volumes: vec![volume.to_string()],
        ..ResourceRequest::default()
    }
}

fn write(volume: &str) -> ResourceRequest {
    ResourceRequest {
        run: RunClass::Blocking,
        write_volumes: vec![volume.to_string()],
        ..ResourceRequest::default()
    }
}

fn metadata(volume: &str) -> ResourceRequest {
    ResourceRequest {
        run: RunClass::Blocking,
        metadata_volumes: vec![volume.to_string()],
        ..ResourceRequest::default()
    }
}

#[test]
fn unavailable_blocking_pool_does_not_stall_async_admission() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig::default();
    queue.push(
        NodeId::from_index(0),
        task("blocking"),
        ResourceRequest {
            run: RunClass::Blocking,
            ..ResourceRequest::default()
        },
        TaskPriority::Bulk,
    );
    queue.push(
        NodeId::from_index(1),
        task("async"),
        ResourceRequest {
            run: RunClass::AsyncIo,
            ..ResourceRequest::default()
        },
        TaskPriority::Bulk,
    );

    let selected = queue.pop_next(&config, false).unwrap();
    assert!(matches!(
        selected.task,
        Task::ApplyDeleteManifest { ref install_root } if install_root == &PathBuf::from("async")
    ));
    queue.release(&selected.resources);
    assert!(queue.pop_next(&config, false).is_none());

    let selected = queue.pop_next(&config, true).unwrap();
    assert!(matches!(
        selected.task,
        Task::ApplyDeleteManifest { ref install_root } if install_root == &PathBuf::from("blocking")
    ));
    queue.release(&selected.resources);
}

#[test]
fn md5_batch_members_share_one_cpu_slot_but_keep_volume_pressure() {
    let mut queue = SchedulerQueue::default();
    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        default_volume_policy: VolumeIoPolicy::new(2, 1, 1, 2, VolumeStreamingMode::Mixed),
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    for index in 0..3 {
        queue.push(
            NodeId::from_index(index),
            md5_verify(&format!("{index}.bin")),
            ResourceRequest {
                run: RunClass::Cpu,
                read_volumes: vec!["volume-a".to_string()],
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
    }

    let first = queue.pop_next(&config, true).unwrap();
    assert_eq!(first.resources.run, RunClass::Cpu);
    let second = queue.pop_md5_verify_batch_member(&config).unwrap();
    assert_eq!(second.resources.run, RunClass::AsyncIo);
    assert!(queue.pop_md5_verify_batch_member(&config).is_none());

    queue.release(&second.resources);
    let third = queue.pop_md5_verify_batch_member(&config).unwrap();
    assert_eq!(third.resources.run, RunClass::AsyncIo);
    queue.release(&third.resources);
    queue.release(&first.resources);
}

#[test]
fn restoring_md5_batch_member_recovers_cpu_run_class() {
    let mut queue = SchedulerQueue::default();
    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        default_volume_policy: VolumeIoPolicy::new(2, 1, 1, 2, VolumeStreamingMode::Mixed),
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    for index in 0..2 {
        queue.push(
            NodeId::from_index(index),
            md5_verify(&format!("{index}.bin")),
            ResourceRequest {
                run: RunClass::Cpu,
                read_volumes: vec!["volume-a".to_string()],
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
    }

    let first = queue.pop_next(&config, true).unwrap();
    let follower = queue.pop_md5_verify_batch_member(&config).unwrap();
    assert_eq!(follower.resources.run, RunClass::AsyncIo);
    queue.restore_front(follower);

    // The first task still owns the only CPU slot. A correctly restored follower
    // cannot be dispatched through the async executor while that slot is busy.
    assert!(queue.pop_next(&config, true).is_none());
    queue.release(&first.resources);

    let restored = queue.pop_next(&config, true).unwrap();
    assert_eq!(restored.resources.run, RunClass::Cpu);
    queue.release(&restored.resources);
}

#[test]
fn runnable_task_beyond_priority_lookahead_is_still_admitted() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig::default();
    for index in 0..64 {
        queue.push(
            NodeId::from_index(index),
            task(&format!("blocking-{index}")),
            ResourceRequest {
                run: RunClass::Blocking,
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
    }
    queue.push(
        NodeId::from_index(64),
        task("async-after-lookahead"),
        ResourceRequest {
            run: RunClass::AsyncIo,
            ..ResourceRequest::default()
        },
        TaskPriority::Bulk,
    );

    let selected = queue.pop_next(&config, false).unwrap();
    assert!(matches!(
        selected.task,
        Task::ApplyDeleteManifest { ref install_root }
            if install_root == &PathBuf::from("async-after-lookahead")
    ));
    queue.release(&selected.resources);
}

#[test]
fn observed_selection_reports_priority_lookahead_exhaustion_without_changing_choice() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig::default();
    for index in 0..64 {
        queue.push(
            NodeId::from_index(index),
            task(&format!("blocking-{index}")),
            ResourceRequest {
                run: RunClass::Blocking,
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
    }
    queue.push(
        NodeId::from_index(64),
        task("async-after-lookahead"),
        ResourceRequest {
            run: RunClass::AsyncIo,
            ..ResourceRequest::default()
        },
        TaskPriority::Bulk,
    );

    let mut trace = SchedulerTraceRecorder::new(true, Instant::now());
    let selected = queue
        .pop_next_observed(&config, false, &mut trace, 7)
        .unwrap();
    assert!(matches!(
        selected.task,
        Task::ApplyDeleteManifest { ref install_root }
            if install_root == &PathBuf::from("async-after-lookahead")
    ));
    queue.release(&selected.resources);

    let trace = trace
        .finish()
        .expect("trace finish")
        .expect("trace enabled");
    let decision = trace.events.iter().find_map(|event| match &event.kind {
        SchedulerTraceEventKind::Decision(decision) => Some(decision),
        _ => None,
    });
    let decision = decision.expect("selected task must emit a decision");
    assert_eq!(decision.ready_frontier_len, 65);
    assert_eq!(decision.ready_backlog_len, 7);
    assert_eq!(decision.candidate_index, 64);
    assert!(decision.lookahead_exhausted);
    assert!(!decision.batch_member);
}

#[test]
fn observed_probe_reports_resource_block_without_forcing_an_admission() {
    let mut queue = SchedulerQueue::default();
    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    for index in 0..2 {
        queue.push(
            NodeId::from_index(index),
            task(&format!("cpu-{index}")),
            ResourceRequest {
                run: RunClass::Cpu,
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
    }

    let first = queue.pop_next(&config, true).unwrap();
    let mut trace = SchedulerTraceRecorder::new(true, Instant::now());
    assert!(queue
        .pop_next_observed(&config, true, &mut trace, 0)
        .is_none());
    let trace = trace
        .finish()
        .expect("trace finish")
        .expect("trace enabled");
    let blocked_probes = trace
        .events
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                SchedulerTraceEventKind::Considered { blocked_by, .. }
                    if blocked_by.contains(&AdmissionBlockReason::Cpu)
            )
        })
        .count();
    assert_eq!(
        blocked_probes, 1,
        "an unrestricted CPU probe must not scan the same lane twice"
    );
    assert!(queue.pop_next(&config, true).is_none());
    queue.release(&first.resources);
    let remaining = queue.pop_next(&config, true).unwrap();
    assert_eq!(remaining.node_id, NodeId::from_index(1));
    queue.release(&remaining.resources);
}

#[test]
fn volume_writer_blocks_only_the_same_volume() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig::default();
    queue.push(
        NodeId::from_index(0),
        task("a"),
        resources("volume-a"),
        TaskPriority::Bulk,
    );
    queue.push(
        NodeId::from_index(1),
        task("b"),
        resources("volume-b"),
        TaskPriority::Bulk,
    );

    let first = queue.pop_next(&config, true).unwrap();
    let second = queue.pop_next(&config, true).unwrap();
    queue.release(&first.resources);
    queue.release(&second.resources);
}

#[test]
fn default_policy_uses_nvme_limits_and_allows_mixed_io() {
    let config = TaskPoolConfig {
        blocking_slots: 200,
        ..TaskPoolConfig::default()
    };
    let admission = AdmissionSnapshot::default();
    let reader = read("volume-a");
    let writer = write("volume-a");
    let metadata = metadata("volume-a");
    let mut state = ResourceState::default();

    assert_eq!(
        config.default_volume_policy,
        VolumeIoPolicy::new(16, 16, 128, 32, VolumeStreamingMode::Mixed)
    );
    for _ in 0..128 {
        state.acquire(&metadata);
    }
    assert!(!state.can_acquire(&metadata, &config, &admission));

    for _ in 0..16 {
        assert!(state.can_acquire(&reader, &config, &admission));
        state.acquire(&reader);
    }
    for _ in 0..16 {
        assert!(state.can_acquire(&writer, &config, &admission));
        state.acquire(&writer);
    }
    assert!(!state.can_acquire(&reader, &config, &admission));
    assert!(!state.can_acquire(&writer, &config, &admission));
}

#[test]
fn same_volume_copy_consumes_both_mixed_streaming_credits() {
    let config = TaskPoolConfig {
        default_volume_policy: VolumeIoPolicy::new(2, 1, 1, 3, VolumeStreamingMode::Mixed),
        ..Default::default()
    };
    let admission = AdmissionSnapshot::default();
    let copy = ResourceRequest {
        read_volumes: vec!["volume-a".to_string()],
        write_volumes: vec!["volume-a".to_string()],
        ..ResourceRequest::default()
    };
    let mut state = ResourceState::default();

    assert!(state.can_acquire(&copy, &config, &admission));
    state.acquire(&copy);
    assert!(state.can_acquire(&read("volume-a"), &config, &admission));
    assert!(!state.can_acquire(&write("volume-a"), &config, &admission));
}

#[test]
fn exclusive_policy_keeps_streaming_and_metadata_separate() {
    let config = TaskPoolConfig {
        default_volume_policy: VolumeIoPolicy::new(1, 1, 1, 1, VolumeStreamingMode::Exclusive),
        ..Default::default()
    };
    let admission = AdmissionSnapshot::default();
    let reader = read("volume-a");
    let mut state = ResourceState::default();

    state.acquire(&reader);
    assert!(!state.can_acquire(&write("volume-a"), &config, &admission));
    assert!(!state.can_acquire(&metadata("volume-a"), &config, &admission));

    let copy = ResourceRequest {
        read_volumes: vec!["volume-a".to_string()],
        write_volumes: vec!["volume-a".to_string()],
        ..ResourceRequest::default()
    };
    assert!(ResourceState::default().can_acquire(&copy, &config, &admission));
}

#[test]
fn aged_writer_reserves_pressure_without_stopping_all_mixed_mode_readers() {
    let config = TaskPoolConfig::default();
    let admission = AdmissionSnapshot {
        reserved_write_volumes: ["volume-a".to_string()].into_iter().collect(),
        ..AdmissionSnapshot::default()
    };
    let reader = read("volume-a");
    let writer = write("volume-a");
    let mut state = ResourceState::default();

    assert!(state.can_acquire(&reader, &config, &admission));
    state.acquire(&reader);
    assert!(state.can_acquire(&reader, &config, &admission));
    state.acquire(&reader);
    assert!(state.can_acquire(&writer, &config, &admission));
    assert!(state.can_acquire(&metadata("volume-a"), &config, &admission));
}

#[test]
fn aged_writer_stops_new_exclusive_work_until_the_volume_drains() {
    let config = TaskPoolConfig {
        default_volume_policy: VolumeIoPolicy::new(1, 1, 1, 1, VolumeStreamingMode::Exclusive),
        ..Default::default()
    };
    let admission = AdmissionSnapshot {
        reserved_write_volumes: ["volume-a".to_string()].into_iter().collect(),
        ..AdmissionSnapshot::default()
    };

    assert!(!ResourceState::default().can_acquire(&read("volume-a"), &config, &admission,));
    assert!(!ResourceState::default().can_acquire(&metadata("volume-a"), &config, &admission,));
    assert!(ResourceState::default().can_acquire(&write("volume-a"), &config, &admission,));
}

#[test]
fn per_volume_override_can_select_an_exclusive_policy() {
    let mut config = TaskPoolConfig::default();
    config.volume_policies.insert(
        "volume-a".to_string(),
        VolumeIoPolicy::new(1, 1, 1, 1, VolumeStreamingMode::Exclusive),
    );
    let admission = AdmissionSnapshot::default();
    let mut state = ResourceState::default();

    state.acquire(&read("volume-a"));
    assert!(!state.can_acquire(&write("volume-a"), &config, &admission));
    assert!(state.can_acquire(&write("volume-b"), &config, &admission));
}

#[test]
fn reuse_queue_limit_limits_verified_but_uncommitted_files() {
    let config = TaskPoolConfig {
        reuse_queue_limit: 1,
        ..Default::default()
    };
    let probe = ResourceRequest {
        reuse_probe: true,
        read_volumes: vec!["volume-a".to_string()],
        ..ResourceRequest::default()
    };
    let admission = AdmissionSnapshot {
        queued_reuse_commits: 1,
        ..AdmissionSnapshot::default()
    };
    assert!(!ResourceState::default().can_acquire(&probe, &config, &admission));
}

#[test]
fn queued_reuse_probes_do_not_count_as_uncommitted_reuse_files() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig {
        reuse_queue_limit: 2,
        ..Default::default()
    };
    for index in 0..3 {
        queue.push(
            NodeId::from_index(index),
            task(&format!("probe-{index}")),
            ResourceRequest {
                run: RunClass::Cpu,
                reuse_probe: true,
                read_volumes: vec!["volume-a".to_string()],
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
    }

    let selected = queue
        .pop_next(&config, true)
        .expect("queued probes must not deadlock reuse admission");
    queue.release(&selected.resources);
}

#[test]
fn writer_reservation_waits_for_the_configured_delay() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig {
        default_volume_policy: VolumeIoPolicy::new(1, 1, 1, 1, VolumeStreamingMode::Exclusive),
        volume_write_reservation_delay: std::time::Duration::from_secs(60),
        ..Default::default()
    };
    queue.push(
        NodeId::from_index(0),
        task("writer"),
        write("volume-a"),
        TaskPriority::Bulk,
    );
    queue.push(
        NodeId::from_index(1),
        task("reader"),
        read("volume-a"),
        TaskPriority::Bulk,
    );

    let selected = queue.pop_next(&config, true).unwrap();
    assert!(matches!(
        selected.task,
        Task::ApplyDeleteManifest { ref install_root } if install_root == &PathBuf::from("reader")
    ));
    queue.release(&selected.resources);
}

#[test]
fn zero_writer_reservation_delay_prioritizes_the_waiting_writer() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig {
        default_volume_policy: VolumeIoPolicy::new(1, 1, 1, 1, VolumeStreamingMode::Exclusive),
        volume_write_reservation_delay: std::time::Duration::ZERO,
        ..Default::default()
    };
    queue.push(
        NodeId::from_index(0),
        task("writer"),
        write("volume-a"),
        TaskPriority::Bulk,
    );
    queue.push(
        NodeId::from_index(1),
        task("reader"),
        read("volume-a"),
        TaskPriority::Bulk,
    );

    let selected = queue.pop_next(&config, true).unwrap();
    assert!(matches!(
        selected.task,
        Task::ApplyDeleteManifest { ref install_root } if install_root == &PathBuf::from("writer")
    ));
    queue.release(&selected.resources);
}

#[test]
fn runnable_tasks_prefer_smaller_work_on_the_same_backlogged_volume() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig::default();
    let mut large = resources("volume-a");
    large.run = RunClass::Blocking;
    large.priority_cost = 1024;
    let mut small = resources("volume-a");
    small.run = RunClass::Blocking;
    small.priority_cost = 1;
    queue.push(
        NodeId::from_index(0),
        task("large"),
        large,
        TaskPriority::Bulk,
    );
    queue.push(
        NodeId::from_index(1),
        task("small"),
        small,
        TaskPriority::Bulk,
    );

    let selected = queue.pop_next(&config, true).unwrap();
    assert!(matches!(
        selected.task,
        Task::ApplyDeleteManifest { ref install_root } if install_root == &PathBuf::from("small")
    ));
    queue.release(&selected.resources);
}

#[test]
fn mutation_paths_block_ancestors_and_descendants_only() {
    let config = TaskPoolConfig::default();
    let admission = AdmissionSnapshot::default();
    let parent = ResourceRequest {
        mutation_paths: vec!["c:/game/data".to_string()],
        ..ResourceRequest::default()
    };
    let child = ResourceRequest {
        mutation_paths: vec!["c:/game/data/file.bin".to_string()],
        ..ResourceRequest::default()
    };
    let sibling = ResourceRequest {
        mutation_paths: vec!["c:/game/other/file.bin".to_string()],
        ..ResourceRequest::default()
    };
    let mut state = ResourceState::default();

    state.acquire(&parent);
    assert!(!state.can_acquire(&child, &config, &admission));
    assert!(state.can_acquire(&sibling, &config, &admission));
    state.release(&parent);
    assert!(state.can_acquire(&child, &config, &admission));
}

#[test]
fn archive_commit_limits_same_volume_metadata_and_cross_volume_copies() {
    let mut config = TaskPoolConfig::default();
    // This test isolates the archive-commit lane. Keep the unrelated blocking
    // lane from becoming the limit on small CI/VM machines.
    config.blocking_slots = config.blocking_slots.max(3);
    let admission = AdmissionSnapshot::default();
    let metadata_commit = ResourceRequest {
        archive_commit_volumes: vec![("volume-a".to_string(), false)],
        ..ResourceRequest::default()
    };
    let copy_commit = ResourceRequest {
        archive_commit_volumes: vec![("volume-b".to_string(), true)],
        ..ResourceRequest::default()
    };
    let mut state = ResourceState::default();

    state.acquire(&metadata_commit);
    assert!(!state.can_acquire(&metadata_commit, &config, &admission));
    state.release(&metadata_commit);

    for _ in 0..3 {
        assert!(state.can_acquire(&copy_commit, &config, &admission));
        state.acquire(&copy_commit);
    }
    assert!(!state.can_acquire(&copy_commit, &config, &admission));
}

#[test]
fn admission_snapshot_is_reused_across_one_dispatch_wave() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig {
        blocking_slots: 8,
        ..TaskPoolConfig::default()
    };
    for index in 0..4 {
        queue.push(
            NodeId::from_index(index),
            task(&format!("task-{index}")),
            resources("volume-a"),
            TaskPriority::Bulk,
        );
    }

    let mut selected = Vec::new();
    while let Some(task) = queue.pop_next(&config, true) {
        selected.push(task);
    }

    assert_eq!(selected.len(), 4);
    assert_eq!(queue.admission_rebuilds(), 1);
}

#[test]
fn selected_reuse_commit_is_not_double_counted_in_cached_admission() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig {
        reuse_queue_limit: 2,
        ..TaskPoolConfig::default()
    };
    queue.push(
        NodeId::from_index(0),
        task("commit"),
        ResourceRequest {
            run: RunClass::AsyncIo,
            reuse_commit: true,
            ..ResourceRequest::default()
        },
        TaskPriority::Bulk,
    );
    queue.push(
        NodeId::from_index(1),
        task("probe"),
        ResourceRequest {
            run: RunClass::AsyncIo,
            reuse_probe: true,
            ..ResourceRequest::default()
        },
        TaskPriority::Bulk,
    );

    let commit = queue.pop_next(&config, true).unwrap();
    assert!(commit.resources.reuse_commit);
    let probe = queue.pop_next(&config, true).unwrap();
    assert!(probe.resources.reuse_probe);
    assert_eq!(queue.admission_rebuilds(), 1);
}

#[test]
fn cached_admission_expires_when_writer_reservation_becomes_due() {
    let mut queue = SchedulerQueue::default();
    let config = TaskPoolConfig {
        volume_write_reservation_delay: std::time::Duration::from_millis(5),
        ..TaskPoolConfig::default()
    };
    let mut writer = write("volume-a");
    writer.run = RunClass::AsyncIo;
    writer.priority_cost = 100;
    let mut reader = read("volume-a");
    reader.priority_cost = 1;
    queue.push(
        NodeId::from_index(0),
        task("writer"),
        writer,
        TaskPriority::Bulk,
    );
    queue.push(
        NodeId::from_index(1),
        task("reader"),
        reader,
        TaskPriority::Bulk,
    );

    let selected = queue.pop_next(&config, true).unwrap();
    assert!(matches!(
        selected.task,
        Task::ApplyDeleteManifest { ref install_root } if install_root == &PathBuf::from("reader")
    ));
    std::thread::sleep(std::time::Duration::from_millis(10));

    let selected = queue.pop_next(&config, true).unwrap();
    assert!(matches!(
        selected.task,
        Task::ApplyDeleteManifest { ref install_root } if install_root == &PathBuf::from("writer")
    ));
    assert_eq!(queue.admission_rebuilds(), 2);
}

#[test]
#[ignore = "M1 measurement probe; run explicitly with --ignored --nocapture"]
fn m1_trace_overhead_probe() {
    const ITERATIONS: usize = 20_000;

    fn direct(iterations: usize) -> std::time::Duration {
        let config = TaskPoolConfig::default();
        let mut queue = SchedulerQueue::default();
        queue.push(
            NodeId::from_index(0),
            task("m1-overhead"),
            ResourceRequest {
                run: RunClass::AsyncIo,
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
        let started = Instant::now();
        for _ in 0..iterations {
            let scheduled = queue.pop_next(&config, true).unwrap();
            queue.release(&scheduled.resources);
            queue.push(
                scheduled.node_id,
                scheduled.task,
                scheduled.resources,
                TaskPriority::Bulk,
            );
        }
        started.elapsed()
    }

    fn observed(iterations: usize, enabled: bool) -> (std::time::Duration, usize) {
        let config = TaskPoolConfig::default();
        let mut queue = SchedulerQueue::default();
        queue.push(
            NodeId::from_index(0),
            task("m1-overhead"),
            ResourceRequest {
                run: RunClass::AsyncIo,
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
        let mut trace = SchedulerTraceRecorder::new(enabled, Instant::now());
        let started = Instant::now();
        for _ in 0..iterations {
            let scheduled = queue
                .pop_next_observed(&config, true, &mut trace, 0)
                .unwrap();
            queue.release_observed(scheduled.node_id, &scheduled.resources, &config, &mut trace);
            queue.push(
                scheduled.node_id,
                scheduled.task,
                scheduled.resources,
                TaskPriority::Bulk,
            );
        }
        let elapsed = started.elapsed();
        let events = trace
            .finish()
            .expect("trace finish")
            .map_or(0, |trace| trace.events.len());
        (elapsed, events)
    }

    let direct = direct(ITERATIONS);
    let (disabled, disabled_events) = observed(ITERATIONS, false);
    let (enabled, enabled_events) = observed(ITERATIONS, true);
    assert_eq!(disabled_events, 0);
    assert!(enabled_events >= ITERATIONS * 4);

    let ns = |elapsed: std::time::Duration| elapsed.as_nanos() as f64 / ITERATIONS as f64;
    println!(
        "M1_TRACE_OVERHEAD iterations={ITERATIONS} direct_ns_per_selection={:.1} \
         disabled_ns_per_selection={:.1} enabled_ns_per_selection={:.1} \
         disabled_vs_direct={:.3} enabled_vs_direct={:.3} enabled_events={enabled_events}",
        ns(direct),
        ns(disabled),
        ns(enabled),
        disabled.as_secs_f64() / direct.as_secs_f64(),
        enabled.as_secs_f64() / direct.as_secs_f64(),
    );
}

#[test]
fn shared_global_capacity_blocks_a_second_runner_at_the_hard_limit() {
    use crate::task_pool::scheduler::global_capacity::GlobalCapacityAuthority;

    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let authority = GlobalCapacityAuthority::new(&config);
    let runner_a = authority.register();
    let runner_b = authority.register();
    let mut queue_a = SchedulerQueue::default();
    let mut queue_b = SchedulerQueue::default();
    let cpu = ResourceRequest {
        run: RunClass::Cpu,
        ..ResourceRequest::default()
    };
    queue_a.push(
        NodeId::from_index(0),
        task("a"),
        cpu.clone(),
        TaskPriority::Bulk,
    );
    queue_b.push(NodeId::from_index(1), task("b"), cpu, TaskPriority::Bulk);
    let mut trace = SchedulerTraceRecorder::new(false, Instant::now());

    let first = queue_a
        .pop_next_observed_global(&config, true, &runner_a, &mut trace, 0)
        .unwrap();
    assert!(queue_b
        .pop_next_observed_global(&config, true, &runner_b, &mut trace, 0)
        .is_none());

    queue_a.release(&first.resources);
    drop(first);
    let second = queue_b
        .pop_next_observed_global(&config, true, &runner_b, &mut trace, 0)
        .unwrap();
    queue_b.release(&second.resources);
    drop(second);
}

#[test]
fn idle_runner_does_not_reserve_its_nominal_global_share() {
    use crate::task_pool::scheduler::global_capacity::GlobalCapacityAuthority;

    let mut config = TaskPoolConfig {
        cpu_slots: 2,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let authority = GlobalCapacityAuthority::new(&config);
    let _idle = authority.register();
    let busy = authority.register();
    let mut queue = SchedulerQueue::default();
    for index in 0..3 {
        queue.push(
            NodeId::from_index(index),
            task(&format!("busy-{index}")),
            ResourceRequest {
                run: RunClass::Cpu,
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
    }
    let mut trace = SchedulerTraceRecorder::new(false, Instant::now());

    let first = queue
        .pop_next_observed_global(&config, true, &busy, &mut trace, 0)
        .unwrap();
    let second = queue
        .pop_next_observed_global(&config, true, &busy, &mut trace, 0)
        .unwrap();
    assert!(queue
        .pop_next_observed_global(&config, true, &busy, &mut trace, 0)
        .is_none());

    queue.release(&first.resources);
    drop(first);
    queue.release(&second.resources);
    drop(second);
}

#[test]
fn waking_runner_reclaims_released_capacity_before_borrower_can_reborrow() {
    use crate::task_pool::scheduler::global_capacity::GlobalCapacityAuthority;

    let mut config = TaskPoolConfig {
        cpu_slots: 2,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let authority = GlobalCapacityAuthority::new(&config);
    let waking = authority.register();
    let borrower = authority.register();
    let mut waking_queue = SchedulerQueue::default();
    let mut borrower_queue = SchedulerQueue::default();
    let cpu = ResourceRequest {
        run: RunClass::Cpu,
        ..ResourceRequest::default()
    };
    waking_queue.push(
        NodeId::from_index(0),
        task("waking"),
        cpu.clone(),
        TaskPriority::Bulk,
    );
    for index in 1..=3 {
        borrower_queue.push(
            NodeId::from_index(index),
            task(&format!("borrower-{index}")),
            cpu.clone(),
            TaskPriority::Bulk,
        );
    }
    let mut trace = SchedulerTraceRecorder::new(false, Instant::now());

    let first = borrower_queue
        .pop_next_observed_global(&config, true, &borrower, &mut trace, 0)
        .unwrap();
    let second = borrower_queue
        .pop_next_observed_global(&config, true, &borrower, &mut trace, 0)
        .unwrap();
    // The borrower is already at its local/global hard limit, so its extra
    // queued task cannot establish a speculative waiter ahead of real demand.
    assert!(borrower_queue
        .pop_next_observed_global(&config, true, &borrower, &mut trace, 0)
        .is_none());
    assert!(waking_queue
        .pop_next_observed_global(&config, true, &waking, &mut trace, 0)
        .is_none());

    borrower_queue.release(&first.resources);
    drop(first);
    // The first released slot is reserved for the waking runner; the borrower
    // cannot immediately turn the released credit back into another borrow.
    assert!(borrower_queue
        .pop_next_observed_global(&config, true, &borrower, &mut trace, 0)
        .is_none());
    let reclaimed = waking_queue
        .pop_next_observed_global(&config, true, &waking, &mut trace, 0)
        .unwrap();

    borrower_queue.release(&second.resources);
    drop(second);
    waking_queue.release(&reclaimed.resources);
    drop(reclaimed);
}

#[test]
fn observed_global_denial_is_visible_in_m1_trace() {
    use crate::task_pool::scheduler::global_capacity::GlobalCapacityAuthority;

    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        scheduler_trace: true,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let authority = GlobalCapacityAuthority::new(&config);
    let holder = authority.register();
    let waiter = authority.register();
    let mut holder_queue = SchedulerQueue::default();
    let mut waiter_queue = SchedulerQueue::default();
    let cpu = ResourceRequest {
        run: RunClass::Cpu,
        ..ResourceRequest::default()
    };
    holder_queue.push(
        NodeId::from_index(0),
        task("holder"),
        cpu.clone(),
        TaskPriority::Bulk,
    );
    waiter_queue.push(
        NodeId::from_index(1),
        task("waiter"),
        cpu,
        TaskPriority::Bulk,
    );
    let mut trace = SchedulerTraceRecorder::new(true, Instant::now());

    let held = holder_queue
        .pop_next_observed_global(&config, true, &holder, &mut trace, 0)
        .unwrap();
    assert!(waiter_queue
        .pop_next_observed_global(&config, true, &waiter, &mut trace, 0)
        .is_none());
    let finished = trace.finish().unwrap().unwrap();
    assert!(finished.events.iter().any(|event| matches!(
        &event.kind,
        SchedulerTraceEventKind::Considered { blocked_by, .. }
            if blocked_by.contains(&AdmissionBlockReason::GlobalCpu)
    )));

    holder_queue.release(&held.resources);
    drop(held);
}

#[test]
fn abandoned_admitted_task_releases_global_capacity_by_ownership() {
    use crate::task_pool::scheduler::global_capacity::GlobalCapacityAuthority;

    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let authority = GlobalCapacityAuthority::new(&config);
    let runner = authority.register();
    let mut queue = SchedulerQueue::default();
    queue.push(
        NodeId::from_index(0),
        task("abandoned"),
        ResourceRequest {
            run: RunClass::Cpu,
            ..ResourceRequest::default()
        },
        TaskPriority::Bulk,
    );
    let mut trace = SchedulerTraceRecorder::new(false, Instant::now());
    let scheduled = queue
        .pop_next_observed_global(&config, true, &runner, &mut trace, 0)
        .unwrap();
    assert_eq!(authority.snapshot().0.cpu, 1);

    // A runner-level error/shutdown drops its local queue state. The admitted
    // task still owns the global lease, so abandoning that task returns the
    // command-wide credit without a separate rollback protocol.
    drop(queue);
    drop(scheduled);
    assert_eq!(authority.snapshot().0.cpu, 0);
}

#[test]
fn restore_front_returns_global_capacity_before_retry() {
    use crate::task_pool::scheduler::global_capacity::GlobalCapacityAuthority;

    let mut config = TaskPoolConfig {
        blocking_slots: 1,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let authority = GlobalCapacityAuthority::new(&config);
    let runner = authority.register();
    let mut queue = SchedulerQueue::default();
    queue.push(
        NodeId::from_index(0),
        task("retry"),
        ResourceRequest {
            run: RunClass::Blocking,
            ..ResourceRequest::default()
        },
        TaskPriority::Bulk,
    );
    let mut trace = SchedulerTraceRecorder::new(false, Instant::now());
    let scheduled = queue
        .pop_next_observed_global(&config, true, &runner, &mut trace, 0)
        .unwrap();
    assert_eq!(authority.snapshot().0.blocking, 1);
    queue.restore_front(scheduled);
    assert_eq!(authority.snapshot().0.blocking, 0);

    let scheduled = queue
        .pop_next_observed_global(&config, true, &runner, &mut trace, 0)
        .unwrap();
    queue.release(&scheduled.resources);
    drop(scheduled);
    assert_eq!(authority.snapshot().0.blocking, 0);
}

#[test]
#[ignore = "M2 synthetic scheduler-accounting overhead probe; run explicitly with --ignored --nocapture"]
fn m2_shared_accounting_overhead_probe() {
    use crate::task_pool::scheduler::global_capacity::GlobalCapacityAuthority;
    use std::time::Duration;

    const ITERATIONS: usize = 20_000;
    fn run_local(config: &TaskPoolConfig) -> Duration {
        let mut queue = SchedulerQueue::default();
        queue.push(
            NodeId::from_index(0),
            task("local"),
            ResourceRequest {
                run: RunClass::Cpu,
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
        let started = Instant::now();
        for _ in 0..ITERATIONS {
            let scheduled = queue.pop_next(config, true).unwrap();
            let node_id = scheduled.node_id;
            let task = scheduled.task.clone();
            let resources = scheduled.resources.clone();
            queue.release(&scheduled.resources);
            drop(scheduled);
            queue.push(node_id, task, resources, TaskPriority::Bulk);
        }
        started.elapsed()
    }

    fn run_global(config: &TaskPoolConfig) -> Duration {
        let authority = GlobalCapacityAuthority::new(config);
        let runner = authority.register();
        let mut queue = SchedulerQueue::default();
        queue.push(
            NodeId::from_index(0),
            task("global"),
            ResourceRequest {
                run: RunClass::Cpu,
                ..ResourceRequest::default()
            },
            TaskPriority::Bulk,
        );
        let mut trace = SchedulerTraceRecorder::new(false, Instant::now());
        let started = Instant::now();
        for _ in 0..ITERATIONS {
            let scheduled = queue
                .pop_next_observed_global(config, true, &runner, &mut trace, 0)
                .unwrap();
            let node_id = scheduled.node_id;
            let task = scheduled.task.clone();
            let resources = scheduled.resources.clone();
            queue.release(&scheduled.resources);
            drop(scheduled);
            queue.push(node_id, task, resources, TaskPriority::Bulk);
        }
        assert_eq!(authority.snapshot().0.cpu, 0);
        started.elapsed()
    }

    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let local = run_local(&config);
    let global = run_global(&config);
    println!(
        "M2_ACCOUNTING_OVERHEAD iterations={ITERATIONS} local_ns_per_cycle={:.1} global_ns_per_cycle={:.1} global_vs_local={:.3}",
        local.as_nanos() as f64 / ITERATIONS as f64,
        global.as_nanos() as f64 / ITERATIONS as f64,
        global.as_secs_f64() / local.as_secs_f64(),
    );
}
