use super::*;
use crate::patch_apply::hdiff_sf20::HdiffCheckpoint;
use crate::task_pool::types::{PatchApplyWork, PreparedHdiffPatchOutput};
use crate::{PatchPlan, PlannedPatchEntry, PlannedPatchSource};
use md5::Digest;
use std::path::{Path, PathBuf};
use std::process::Command;

const CHILD: &str = "GRIFFR_RETENTION_TEST_CHILD";
const FIXTURE_ROOT: &str = "GRIFFR_RETENTION_TEST_ROOT";
const TEST_NAME: &str = "task_pool::scheduler::retention_tests::runner_group_retention_liveness";

struct Fixture {
    patch: Arc<PatchApplyWork>,
    base: PathBuf,
    payload: PathBuf,
    target: PathBuf,
    temporary: PathBuf,
    expected: Vec<u8>,
}

impl Fixture {
    fn new(root: &Path) -> Self {
        let vfs = root.join("VFS");
        let stage = root.join("stage");
        std::fs::create_dir_all(&vfs).unwrap();
        std::fs::create_dir_all(&stage).unwrap();
        let base = vfs.join("base.bin");
        let payload = stage.join("delta.patch");
        let target = vfs.join("target.bin");
        let old = (0..8192)
            .map(|n| ((n * 47 + 13) % 256) as u8)
            .collect::<Vec<_>>();
        let mut expected = old.clone();
        for (i, value) in expected[2550..2850].iter_mut().enumerate() {
            *value = ((i * 17) % 256) as u8;
        }
        std::fs::write(&base, &old).unwrap();
        std::fs::write(
            &payload,
            include_bytes!("../../../patch_apply/hdiff_sf20_reference_zstd.patch"),
        )
        .unwrap();
        let patch = PatchApplyWork::with_hdiff_budget(
            PatchPlan {
                schema_version: PatchPlan::SCHEMA_VERSION,
                install_root: root.to_path_buf(),
                stage_root: stage,
                vfs_base_path: "VFS".into(),
                vfs_destination: vfs.clone(),
                work_dir: None,
                entries: vec![PlannedPatchEntry {
                    name: "target.bin".into(),
                    destination: target.clone(),
                    expected_md5: griffr_core::to_hex(&md5::Md5::digest(&expected)),
                    expected_size: expected.len() as u64,
                    source: PlannedPatchSource::Hdiff {
                        base: base.clone(),
                        payload: "delta.patch".into(),
                        base_md5: griffr_core::to_hex(&md5::Md5::digest(&old)),
                        base_size: old.len() as u64,
                    },
                }],
                delete_paths: Vec::new(),
                deferred_paths: Vec::new(),
            },
            1024,
        );
        Self {
            patch,
            base,
            payload,
            target,
            temporary: vfs.join("retained"),
            expected,
        }
    }

    fn task(&self, checkpoint: HdiffCheckpoint, retained: Option<HdiffMemoryLease>) -> Task {
        Task::DecodeHdiffPatchEntry {
            patch: self.patch.clone(),
            entry_index: 0,
            prepared: PreparedHdiffPatchOutput::create(self.temporary.clone(), false).unwrap(),
            checkpoint,
            retained,
        }
    }

    fn paused_decode(&self, runner: &TaskPoolRunner) -> Task {
        let request = ResourceRequest {
            run: RunClass::AsyncIo,
            cpu_on_async: true,
            hdiff_decoder_start: true,
            ..ResourceRequest::default()
        };
        let mut lease = runner.global_capacity.with_admission(|admission| {
            assert!(admission.allows(&request));
            admission.acquire(&request)
        });
        let checkpoint = HdiffCheckpoint::default();
        let prepared = PreparedHdiffPatchOutput::create(self.temporary.clone(), false).unwrap();
        let rt = compio::runtime::Runtime::new().unwrap();
        let checkpoint = rt
            .block_on(checkpoint.advance(
                &self.base,
                &self.payload,
                prepared.path(),
                self.expected.len() as u64,
                1024,
            ))
            .unwrap()
            .expect("fixture must pause after the first slice");
        let retained = lease.take_hdiff_memory().unwrap();
        drop(lease);
        let confirmed = checkpoint.has_preallocated_output();
        let task = Task::DecodeHdiffPatchEntry {
            patch: self.patch.clone(),
            entry_index: 0,
            prepared,
            checkpoint,
            retained: Some(retained),
        };
        let demand = super::routing::task_resources(&task);
        assert!(!demand.hdiff_decoder_start);
        assert!(!demand.write_volumes.is_empty());
        assert!(demand.service_estimate.storage_write_bytes > 0);
        assert_eq!(demand.storage_reservations.is_empty(), confirmed);
        #[cfg(windows)]
        assert!(
            confirmed,
            "Windows fixture must retain its physical allocation"
        );
        task
    }
}

// A regression in either admission path can deadlock the coordinators. Only
// this fixture subprocess can be terminated by the test's deadline.
#[test]
fn runner_group_retention_liveness() {
    if let Some(case) = std::env::var_os(CHILD) {
        let root = PathBuf::from(std::env::var_os(FIXTURE_ROOT).unwrap());
        let case = case.to_str().unwrap();
        let (slots, tracing) = match case {
            "untraced" => (1, false),
            "traced" => (1, true),
            "two-slots" => (2, true),
            _ => panic!("unknown retention test case"),
        };
        run_case(&root, slots, tracing);
        return;
    }

    for case in ["untraced", "traced", "two-slots"] {
        let temp = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD, case)
            .env(FIXTURE_ROOT, temp.path())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "{case}: fixture failed with {status}");
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{case}: retained decoder and waiter did not make progress");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn run_case(root: &Path, slots: usize, tracing: bool) {
    let mut config = TaskPoolConfig {
        cpu_slots: slots,
        scheduler_trace: tracing,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool_for_runners(slots + 1);
    let group = TaskPoolRunnerGroup::new(config.clone()).unwrap();
    let mut owners = (0..slots)
        .map(|index| {
            let runner = group.runner(config.clone()).unwrap();
            let fixture = Fixture::new(&root.join(format!("owner-{index}")));
            let continuation = fixture.paused_decode(&runner);
            assert_eq!(group.global_capacity.snapshot().0.cpu, 0);
            (runner, fixture, continuation)
        })
        .collect::<Vec<_>>();
    let mut contender = group.runner(config).unwrap();
    let fixture = Fixture::new(&root.join("contender"));
    let mut tasks = vec![fixture.task(HdiffCheckpoint::default(), None)];
    let mixed = slots > 1;
    let server = mixed.then(|| {
        use crate::task_pool::TransferClass;
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let download = fixture.base.with_file_name("download.bin");
        tasks.push(Task::Download {
            url: format!("http://{address}/fixture"),
            dest: download.clone(),
            logical_path: "download.bin".to_owned(),
            expected_hash: griffr_core::to_hex(&md5::Md5::digest(b"fixture")).into(),
            expected_size: Some(7),
            retry_count: 0,
            transfer_class: TransferClass::General,
            archive_repair: None,
            resume: None,
        });
        tasks.push(Task::VerifyMetadata {
            path: fixture.base.clone(),
            logical_path: "base.bin".to_owned(),
            expected_hash: "0".repeat(32).into(),
            expected_size: 8192,
            on_fail: None,
        });
        let handle = std::thread::spawn(move || {
            // The parent bounds the entire isolated test, including a faulty
            // admission that never makes the loopback request.
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            assert!(request.starts_with(b"GET /fixture HTTP/"));
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nfixture",
                )
                .unwrap();
        });
        (handle, download)
    });
    let (done_tx, done_rx) = flume::bounded(1);
    std::thread::spawn(move || {
        let result = contender.run_batch(tasks, TaskProgress::disabled());
        done_tx.send(result).unwrap();
    });

    // Wait until B probes while all decoder slots are held and CPU is free.
    // Before the fix untraced B exits here, while traced B registers a CPU
    // waiter that prevents A from running its real decoder continuation.
    let deadline = Instant::now() + Duration::from_secs(4);
    let observer = &owners[0].0.global_capacity;
    while observer.metrics().global_admission_denials == 0 {
        if let Ok(result) = done_rx.try_recv() {
            panic!("retention waiter exited early: {result:?}");
        }
        assert!(
            Instant::now() < deadline,
            "contender never reached admission"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    let (mut owner, owner_fixture, continuation) = owners.pop().unwrap();
    let result = owner
        .run_batch(vec![continuation], TaskProgress::disabled())
        .unwrap();
    verify_success(&owner_fixture, result);
    let result = done_rx
        .recv_timeout(Duration::from_secs(4))
        .unwrap()
        .unwrap();
    if let Some((server, download)) = server {
        // Download includes preparation/verification continuations on the
        // same node, and the metadata check consumes the blocking lane.
        assert_eq!(
            result.metrics.graph.succeeded_nodes, 3,
            "{:?}",
            result.outcomes
        );
        assert!(result.metrics.global_capacity.runner_network_peak >= 1);
        assert!(result.metrics.global_capacity.runner_blocking_peak >= 1);
        server.join().unwrap();
        assert_eq!(std::fs::read(download).unwrap(), b"fixture");
        assert_eq!(std::fs::read(&fixture.target).unwrap(), fixture.expected);
        assert!(!fixture.temporary.exists());
    } else {
        verify_success(&fixture, result);
    }

    // A malformed decoder still releases both leases and leaves the
    // pre-existing target untouched when the shared Dispatcher reports it.
    let failed = Fixture::new(&root.join("failed"));
    std::fs::write(&failed.payload, b"invalid payload").unwrap();
    std::fs::write(&failed.target, b"previous").unwrap();
    let result = owner
        .run_batch(
            vec![failed.task(HdiffCheckpoint::default(), None)],
            TaskProgress::disabled(),
        )
        .unwrap();
    assert_eq!(result.metrics.graph.failed_nodes, 1);
    assert_eq!(std::fs::read(&failed.target).unwrap(), b"previous");
    assert!(!failed.temporary.exists());

    // Inject a panic after consuming a real retained cursor on a worker.
    // The partial output and allocation handle must be dropped before retry.
    let panicked = Fixture::new(&root.join("panicked"));
    std::fs::write(&panicked.target, b"previous").unwrap();
    let mut continuation = panicked.paused_decode(&owner);
    let Task::DecodeHdiffPatchEntry { checkpoint, .. } = &mut continuation else {
        unreachable!();
    };
    checkpoint.inject_panic_after_take();
    let result = owner
        .run_batch(vec![continuation], TaskProgress::disabled())
        .unwrap();
    assert_eq!(result.metrics.graph.failed_nodes, 1, "{result:?}");
    assert!(format!("{:?}", result.outcomes).contains("task run panicked"));
    assert_eq!(std::fs::read(&panicked.target).unwrap(), b"previous");
    assert!(panicked.base.is_file() && panicked.payload.is_file());
    assert!(!panicked.temporary.exists());
    verify_success(
        &panicked,
        owner
            .run_batch(
                vec![panicked.task(HdiffCheckpoint::default(), None)],
                TaskProgress::disabled(),
            )
            .unwrap(),
    );

    // A retained continuation discarded before dispatch releases its slot
    // and private temporary directory with the task's final owner.
    for (runner, fixture, continuation) in owners {
        drop(continuation);
        assert!(!fixture.temporary.exists());
        drop(runner);
    }
    assert_eq!(group.global_capacity.snapshot().0, Default::default());
    let request = ResourceRequest {
        hdiff_decoder_start: true,
        ..ResourceRequest::default()
    };
    let leases = (0..slots)
        .map(|_| {
            owner.global_capacity.with_admission(|admission| {
                assert!(admission.allows(&request), "decoder lease leaked");
                admission.acquire(&request)
            })
        })
        .collect::<Vec<_>>();
    drop(leases);
}

fn verify_success(fixture: &Fixture, result: TaskPoolResult) {
    assert_eq!(
        result.metrics.graph.failed_nodes, 0,
        "{:?}",
        result.outcomes
    );
    assert_eq!(result.metrics.graph.succeeded_nodes, 1);
    assert_eq!(std::fs::read(&fixture.target).unwrap(), fixture.expected);
    assert!(!fixture.temporary.exists());
}

#[test]
fn captured_retention_has_node_ownership_and_explicit_release() {
    use crate::task_pool::workload::{
        replay_workload, validate_workload_trace, CompactWorkload, ReplayPolicy, WorkUnitPhase,
        WorkloadCaptureConfig, WorkloadEventKind, WorkloadOccupancyAction, WorkloadRecordPayload,
        WorkloadTrace,
    };

    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&temp.path().join("install"));
    let path = temp.path().join("trace.ndjson");
    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        workload_capture: Some(WorkloadCaptureConfig::streaming_strict(&path, "test")),
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let mut runner = TaskPoolRunner::new(config).unwrap();
    verify_success(
        &fixture,
        runner
            .run_batch(
                vec![fixture.task(HdiffCheckpoint::default(), None)],
                TaskProgress::disabled(),
            )
            .unwrap(),
    );

    let trace = WorkloadTrace::from_path(path).unwrap();
    assert!(validate_workload_trace(&trace).unwrap().replay_authority);
    let compact = CompactWorkload::from_trace(&trace).unwrap();
    assert_eq!(compact.scheduler.hdiff_decoder_slots, 1);
    assert_eq!(
        compact
            .work_units
            .iter()
            .filter(|unit| unit.demand.hdiff_decoder_start)
            .count(),
        1
    );
    let release = compact
        .work_units
        .iter()
        .position(|unit| unit.hdiff_retention_released)
        .unwrap();
    assert_eq!(
        compact.work_units[release].identity.phase,
        WorkUnitPhase::HdiffDecode
    );
    assert_eq!(
        compact.work_units[release + 1].identity.phase,
        WorkUnitPhase::HdiffCommit
    );
    let result = replay_workload(&compact, ReplayPolicy::CurrentProduction).unwrap();
    assert_eq!(
        result.summary.completed_work_units,
        compact.work_units.len()
    );

    // Model the admission/acquire/release emitted by a real rejected
    // dispatch (covered by the saturated-pool test) before successful retry.
    // Use the complete captured decode-to-commit lineage rather than a
    // synthetic commit root with no preceding decoder ownership.
    let commit = &compact.work_units[release + 1].identity;
    let mut retried = trace.clone();
    let mut revoked = Vec::new();
    let mut insert_at = None;
    for (i, record) in trace.records.iter().enumerate() {
        if let WorkloadRecordPayload::Event(event) = &record.payload {
            match &event.kind {
                WorkloadEventKind::Admitted { work_unit, .. } if work_unit == commit => {
                    insert_at = Some(i);
                    revoked.push(record.clone());
                }
                WorkloadEventKind::Occupancy { work_unit, .. } if work_unit == commit => {
                    revoked.push(record.clone());
                }
                _ => {}
            }
        }
    }
    assert_eq!(revoked.len(), 3);
    assert!(
        matches!(&revoked[2].payload, WorkloadRecordPayload::Event(event) if matches!(event.kind, WorkloadEventKind::Occupancy { action: WorkloadOccupancyAction::Release, .. }))
    );
    let index = insert_at.unwrap();
    let elapsed = match &revoked[0].payload {
        WorkloadRecordPayload::Event(event) => event.elapsed_ns,
        _ => unreachable!(),
    };
    for record in &mut revoked {
        if let WorkloadRecordPayload::Event(event) = &mut record.payload {
            event.elapsed_ns = elapsed;
        }
    }
    retried.records.splice(index..index, revoked);
    fn resequence(trace: &mut WorkloadTrace) {
        let count = trace.records.len() as u64;
        let mut events = 0;
        for (index, record) in trace.records.iter_mut().enumerate() {
            record.sequence = index as u64;
            match &mut record.payload {
                WorkloadRecordPayload::Event(event) => {
                    event.event_sequence = events;
                    events += 1;
                }
                WorkloadRecordPayload::Footer(footer) => {
                    footer.record_count = count;
                    footer.event_count = events;
                }
                _ => {}
            }
        }
    }
    resequence(&mut retried);
    assert!(validate_workload_trace(&retried).unwrap().replay_authority);
    let retried_compact = CompactWorkload::from_trace(&retried).unwrap();
    assert_eq!(
        retried_compact, compact,
        "rejected admission is not a service sample or MD5 batch"
    );
    let mut duplicate = retried;
    duplicate.records.remove(index + 2);
    resequence(&mut duplicate);
    assert!(validate_workload_trace(&duplicate)
        .unwrap_err()
        .to_string()
        .contains("duplicate/out-of-order admission"));

    for (generation, starts_decoder, reason) in [
        (0, false, "no retained decoder"),
        (1, true, "duplicate decoder retention acquire"),
    ] {
        let mut invalid = trace.clone();
        for record in &mut invalid.records {
            if let WorkloadRecordPayload::Event(event) = &mut record.payload {
                if let WorkloadEventKind::Routed {
                    work_unit, demand, ..
                } = &mut event.kind
                {
                    if work_unit.phase == WorkUnitPhase::HdiffDecode
                        && work_unit.continuation_generation == generation
                    {
                        demand.hdiff_decoder_start = starts_decoder;
                    }
                }
            }
        }
        let error = validate_workload_trace(&invalid).unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }

    let mut invalid = compact.clone();
    invalid.work_units[release].hdiff_retention_released = false;
    let error = replay_workload(&invalid, ReplayPolicy::CurrentProduction).unwrap_err();
    assert!(error
        .to_string()
        .contains("non-decode work while decoder retention is held"));

    let mut invalid = compact;
    invalid.work_units[release + 1].hdiff_retention_released = true;
    let error = replay_workload(&invalid, ReplayPolicy::CurrentProduction).unwrap_err();
    assert!(error.to_string().contains("released without ownership"));
}

#[test]
fn actual_blocking_dispatch_rejection_preserves_commit_candidate() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path());
    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        blocking_slots: 1,
        dispatcher_threads: 1,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let group = TaskPoolRunnerGroup::new(config.clone()).unwrap();
    let runner = group.runner(config.clone()).unwrap();
    let prepared = PreparedHdiffPatchOutput::create(fixture.temporary.clone(), false).unwrap();
    std::fs::write(prepared.path(), &fixture.expected).unwrap();
    std::fs::write(&fixture.target, b"previous").unwrap();
    let task = Task::CommitHdiffPatchEntry {
        patch: fixture.patch.clone(),
        entry_index: 0,
        prepared,
    };
    let resources = routing::task_resources(&task);
    let mut queue = SchedulerQueue::default();
    queue.push(
        crate::task_pool::NodeId::from_index(0),
        task,
        resources,
        TaskPriority::Continuation,
    );
    let mut trace = SchedulerTraceRecorder::new(false, Instant::now());
    let (finish_tx, finish_rx) = flume::unbounded();
    let (event_tx, _event_rx) = flume::unbounded();
    let (release_tx, done_rx) = occupy_blocking_pool(&runner, &config);
    let scheduled = queue
        .pop_next_observed_global(&config, true, &runner.global_capacity, &mut trace, 0)
        .unwrap();
    assert_eq!(scheduled.resources.run, RunClass::Cpu);
    assert_eq!(runner.global_capacity.metrics().global_cpu_peak, 1);
    let attempt = runner
        .dispatch_scheduled(scheduled, finish_tx.clone(), &event_tx, None)
        .unwrap();
    let DispatchAttempt::BlockingPoolBusy(mut returned) = attempt else {
        panic!("saturated compio pool did not reject commit submission");
    };
    assert_eq!(returned.len(), 1);
    queue.restore_front_observed(returned.pop().unwrap(), &config, &mut trace);
    assert_eq!(group.global_capacity.snapshot().0, Default::default());
    assert!(fixture.temporary.exists());
    assert_eq!(std::fs::read(&fixture.target).unwrap(), b"previous");
    // The same global CPU credit is immediately available again.
    let scheduled = queue
        .pop_next_observed_global(&config, true, &runner.global_capacity, &mut trace, 0)
        .unwrap();
    queue.restore_front_observed(scheduled, &config, &mut trace);
    drop(release_tx);
    for _ in 0..config.blocking_pool_limit {
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let scheduled = queue
            .pop_next_observed_global(&config, true, &runner.global_capacity, &mut trace, 0)
            .unwrap();
        match runner
            .dispatch_scheduled(scheduled, finish_tx.clone(), &event_tx, None)
            .unwrap()
        {
            DispatchAttempt::Submitted => break,
            DispatchAttempt::BlockingPoolBusy(mut returned) => {
                queue.restore_front_observed(returned.pop().unwrap(), &config, &mut trace);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    let finish = finish_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(matches!(finish.run, TaskRun::Succeeded));
    queue.release(&finish.resources);
    drop(finish);
    assert_eq!(group.global_capacity.snapshot().0, Default::default());
    assert_eq!(std::fs::read(&fixture.target).unwrap(), fixture.expected);
    assert!(!fixture.temporary.exists());
}

/// Hold every real compio blocking worker until the caller drops the sender.
/// All fixture waits are bounded, including unwinding on a failed assertion.
fn occupy_blocking_pool(
    runner: &TaskPoolRunner,
    config: &TaskPoolConfig,
) -> (flume::Sender<()>, flume::Receiver<()>) {
    let (release_tx, release_rx) = flume::bounded::<()>(0);
    let (entered_tx, entered_rx) = flume::bounded(config.blocking_pool_limit);
    let (done_tx, done_rx) = flume::bounded(config.blocking_pool_limit);
    // Occupy the actual compio pool, not a mocked dispatch result. Dropping
    // release_tx on unwind also releases all of these fixture workers.
    for _ in 0..config.blocking_pool_limit {
        let release = release_rx.clone();
        let entered = entered_tx.clone();
        let done = done_tx.clone();
        let submitted = runner.dispatcher.dispatch_blocking(move || {
            entered.send(()).unwrap();
            let _ = release.recv_timeout(Duration::from_secs(12));
            let _ = done.send(());
        });
        assert!(submitted.is_ok());
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }
    (release_tx, done_rx)
}

#[test]
fn full_runner_capture_survives_actual_dispatch_rejection() {
    use crate::task_pool::workload::{
        replay_workload, validate_workload_trace, CompactWorkload, ReplayPolicy,
        WorkloadCaptureConfig, WorkloadEventKind, WorkloadRecordPayload, WorkloadTrace,
    };
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&temp.path().join("install"));
    std::fs::write(&fixture.target, b"previous").unwrap();
    let capture = temp.path().join("saturated.ndjson");
    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        blocking_slots: 1,
        dispatcher_threads: 1,
        workload_capture: Some(WorkloadCaptureConfig::streaming_strict(
            &capture,
            "saturated-dispatch",
        )),
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let group = TaskPoolRunnerGroup::new(config.clone()).unwrap();
    let mut runner = group.runner(config.clone()).unwrap();
    let (release_tx, done_rx) = occupy_blocking_pool(&runner, &config);
    let patch = fixture.patch.clone();
    let (tx, rx) = flume::bounded(1);
    let coordinator = std::thread::spawn(move || {
        let result = runner.run_batch(
            vec![Task::ApplyPatchEntry {
                patch,
                entry_index: 0,
            }],
            TaskProgress::disabled(),
        );
        let _ = tx.send(result);
    });
    // The sole CPU task has been admitted and returned its lease, although
    // every blocking worker remains held. Only a real rejection can do this.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let (used, peak) = group.global_capacity.snapshot();
        if peak.cpu == 1 && used.cpu == 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "coordinator did not restore rejected admission"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(std::fs::read(&fixture.target).unwrap(), b"previous");
    drop(release_tx);
    for _ in 0..config.blocking_pool_limit {
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }
    let result = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    coordinator.join().unwrap();
    verify_success(&fixture, result);
    assert_eq!(group.global_capacity.snapshot().0, Default::default());
    let trace = WorkloadTrace::from_path(capture).unwrap();
    assert!(validate_workload_trace(&trace).unwrap().replay_authority);
    let mut admits = 0;
    let mut starts = 0;
    for record in &trace.records {
        if let WorkloadRecordPayload::Event(event) = &record.payload {
            match &event.kind {
                WorkloadEventKind::Admitted { work_unit, .. }
                    if work_unit.continuation_generation == 0 =>
                {
                    admits += 1
                }
                WorkloadEventKind::Started { work_unit }
                    if work_unit.continuation_generation == 0 =>
                {
                    starts += 1
                }
                _ => {}
            }
        }
    }
    assert!(admits >= 2, "trace must contain actual rejected admission");
    assert_eq!(starts, 1);
    let compact = CompactWorkload::from_trace(&trace).unwrap();
    assert!(compact.observed_batch_services.is_empty());
    assert_eq!(
        compact
            .work_units
            .iter()
            .filter(|unit| unit.identity.continuation_generation == 0)
            .count(),
        1
    );
    let replay = replay_workload(&compact, ReplayPolicy::CurrentProduction).unwrap();
    assert_eq!(
        replay.summary.completed_work_units,
        compact.work_units.len()
    );
}

#[test]
fn storage_full_at_allocation_preserves_retry_sources() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(temp.path());
    std::fs::write(&fixture.target, b"previous").unwrap();
    let mut config = TaskPoolConfig {
        cpu_slots: 1,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool();
    let group = TaskPoolRunnerGroup::new(config.clone()).unwrap();
    let mut runner = group.runner(config).unwrap();
    let mut checkpoint = HdiffCheckpoint::default();
    checkpoint.inject_storage_full_on_allocate();
    let result = runner
        .run_batch(
            vec![fixture.task(checkpoint, None)],
            TaskProgress::disabled(),
        )
        .unwrap();
    assert_eq!(result.metrics.graph.failed_nodes, 1);
    assert!(format!("{:?}", result.outcomes).contains("injected allocation storage full"));
    assert_eq!(std::fs::read(&fixture.target).unwrap(), b"previous");
    assert!(fixture.base.is_file() && fixture.payload.is_file());
    assert!(!fixture.temporary.exists());
    assert_eq!(group.global_capacity.snapshot().0, Default::default());
    verify_success(
        &fixture,
        runner
            .run_batch(
                vec![fixture.task(HdiffCheckpoint::default(), None)],
                TaskProgress::disabled(),
            )
            .unwrap(),
    );
    assert_eq!(group.global_capacity.snapshot().0, Default::default());
}
