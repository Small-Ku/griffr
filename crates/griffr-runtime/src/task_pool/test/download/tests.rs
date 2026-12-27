use super::*;

/// Single loopback connection per response, with bounded accept/read/write.
fn download_test_server(
    responses: Vec<(String, Vec<u8>)>,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    use std::io::Read;
    use std::time::{Duration, Instant};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (headers, body) in responses {
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "no download request");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            requests.push(String::from_utf8(request).unwrap().to_ascii_lowercase());
            socket.write_all(headers.as_bytes()).unwrap();
            socket.write_all(&body).unwrap();
        }
        requests
    });
    (format!("http://{addr}/payload"), server)
}

#[cfg(windows)]
fn allocated_bytes(path: &std::path::Path) -> u64 {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileStandardInfo, GetFileInformationByHandleEx, FILE_STANDARD_INFO,
    };
    let file = std::fs::File::open(path).unwrap();
    let mut info = std::mem::MaybeUninit::<FILE_STANDARD_INFO>::uninit();
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileStandardInfo,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
    unsafe { info.assume_init().AllocationSize as u64 }
}

#[cfg(target_os = "linux")]
fn allocated_bytes(path: &std::path::Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).unwrap().blocks() * 512
}

#[test]
fn exhausted_download_retries_keep_only_written_prefix_and_resume() {
    let tmp = tempdir().unwrap();
    let dest = tmp.path().join("payload.bin");
    let part = make_partial_download_path(&dest).unwrap();
    let payload = (0..(32 * 1024 * 1024))
        .map(|i| (i % 251) as u8)
        .collect::<Vec<_>>();
    let size = payload.len() as u64;
    let expected_md5 = griffr_core::to_hex(&Md5::digest(&payload));
    let (url, server) = download_test_server(vec![
        (
            format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"),
            payload[..3 * 1024 * 1024].to_vec(),
        ),
        (
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_owned(),
            Vec::new(),
        ),
    ]);
    let (sender, receiver) = crate::ProgressSender::channel();
    let lane = crate::ProgressLane::INTEGRITY_DOWNLOAD;
    let result = run_tasks_with_progress(
        vec![Task::Download {
            url,
            dest: dest.clone(),
            logical_path: "payload.bin".to_owned(),
            expected_hash: expected_md5.clone().into(),
            expected_size: Some(size),
            retry_count: 0,
            transfer_class: TransferClass::General,
            archive_repair: None,
            resume: None,
        }],
        TaskPoolConfig {
            max_retries: 1,
            ..TaskPoolConfig::default()
        },
        TaskProgress::new(sender).with_download(lane),
    )
    .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(result.metrics.graph.failed_nodes, 1);
    assert!(!dest.exists());
    let prefix = std::fs::read(&part).unwrap();
    assert!(!prefix.is_empty());
    assert!(prefix.len() < payload.len());
    assert_eq!(prefix, payload[..prefix.len()]);
    assert!(requests[1].contains(&format!("range: bytes={}-", prefix.len())));
    #[cfg(any(windows, target_os = "linux"))]
    {
        let allocated = allocated_bytes(&part);
        eprintln!(
            "expected={size} prefix={} allocated={allocated}",
            prefix.len()
        );
        assert!(
            allocated <= prefix.len() as u64 + 1024 * 1024,
            "partial retains excess allocation: {allocated}"
        );
    }
    let updates = std::iter::from_fn(|| receiver.try_recv()).collect::<Vec<_>>();
    assert!(updates
        .iter()
        .any(|u| matches!(u, crate::ProgressUpdate::Failed { lane: l, .. } if *l == lane)));
    assert!(!updates
        .iter()
        .any(|u| matches!(u, crate::ProgressUpdate::Finished { lane: l } if *l == lane)));

    let offset = prefix.len();
    let (url, server) = download_test_server(vec![(
        format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n", payload.len()-offset, offset, size-1, size),
        payload[offset..].to_vec(),
    )]);
    assert_eq!(
        do_download(
            "Griffr test",
            &url,
            &dest,
            &expected_md5,
            Some(size),
            DEFAULT_PROGRESS_BUFFER_BYTES,
            None::<fn(crate::task_pool::download::DownloadProgress)>
        )
        .unwrap(),
        size
    );
    assert!(server.join().unwrap()[0].contains(&format!("range: bytes={offset}-")));
    assert_eq!(std::fs::read(&dest).unwrap(), payload);
    assert!(!part.exists());
}

#[test]
fn checksum_mismatch_discards_partial_without_another_attempt() {
    let tmp = tempdir().unwrap();
    let dest = tmp.path().join("bad.bin");
    let part = make_partial_download_path(&dest).unwrap();
    let (url, server) = download_test_server(vec![(
        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n".to_owned(),
        b"evil".to_vec(),
    )]);
    let md5 = griffr_core::to_hex(&Md5::digest(b"good"));
    let err = do_download(
        "Griffr test",
        &url,
        &dest,
        &md5,
        Some(4),
        DEFAULT_PROGRESS_BUFFER_BYTES,
        None::<fn(crate::task_pool::download::DownloadProgress)>,
    )
    .unwrap_err();
    server.join().unwrap();
    assert!(err.to_string().contains("mismatch"), "{err}");
    assert!(!part.exists());
    assert!(!dest.exists());
}

#[test]
fn interrupted_archive_range_releases_unused_allocation_and_resumes() {
    use crate::download::extractor::{fetch_archive_range_to_cache, ArchiveRangeRequest};
    let tmp = tempdir().unwrap();
    let cache = tmp.path().join("v0000-7-33554439.range");
    let part = cache.with_extension("range.part");
    let payload = (0..(32 * 1024 * 1024))
        .map(|i| (i % 239) as u8)
        .collect::<Vec<_>>();
    let size = payload.len() as u64;
    let start = 7u64;
    let end = start + size;
    let (url, server) = download_test_server(vec![(
        format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {size}\r\nContent-Range: bytes {start}-{}/{end}\r\nConnection: close\r\n\r\n", end-1),
        payload[..3 * 1024 * 1024].to_vec(),
    )]);
    let mut request = ArchiveRangeRequest {
        volume_index: 0,
        local_range: start..end,
        global_range: start..end,
        url,
        cache_path: cache.clone(),
    };
    let runtime = compio::runtime::Runtime::new().unwrap();
    let result = runtime.block_on(fetch_archive_range_to_cache(
        &request,
        "Griffr test",
        DEFAULT_PROGRESS_BUFFER_BYTES,
        |_| {},
    ));
    assert!(result.is_err());
    assert!(server.join().unwrap()[0].contains(&format!("range: bytes={start}-{}", end - 1)));
    assert!(!cache.exists());
    let prefix = std::fs::read(&part).unwrap();
    assert!(!prefix.is_empty());
    assert!(prefix.len() < payload.len());
    assert_eq!(prefix, payload[..prefix.len()]);
    #[cfg(any(windows, target_os = "linux"))]
    {
        let allocated = allocated_bytes(&part);
        eprintln!(
            "archive expected={size} prefix={} allocated={allocated}",
            prefix.len()
        );
        assert!(allocated <= prefix.len() as u64 + 1024 * 1024);
    }
    let offset = prefix.len();
    let (url, server) = download_test_server(vec![(
        format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{end}\r\nConnection: close\r\n\r\n", size-offset as u64, start+offset as u64, end-1),
        payload[offset..].to_vec(),
    )]);
    request.url = url;
    assert_eq!(
        runtime
            .block_on(fetch_archive_range_to_cache(
                &request,
                "Griffr test",
                DEFAULT_PROGRESS_BUFFER_BYTES,
                |_| {}
            ))
            .unwrap(),
        size
    );
    assert!(server.join().unwrap()[0].contains(&format!(
        "range: bytes={}-{}",
        start + offset as u64,
        end - 1
    )));
    assert_eq!(std::fs::read(&cache).unwrap(), payload);
    assert!(!part.exists());
}

#[test]
fn interrupted_download_child_process() {
    let Some(dest) = std::env::var_os("GRIFFR_TEST_INTERRUPTED_DEST") else {
        return;
    };
    let url = std::env::var("GRIFFR_TEST_INTERRUPTED_URL").unwrap();
    let payload = vec![42u8; 16 * 1024 * 1024];
    if std::env::var_os("GRIFFR_TEST_DIRECT_WRITE").is_some() {
        let dest = std::path::Path::new(&dest);
        let mut runner = TaskPoolRunner::new(TaskPoolConfig::default()).unwrap();
        let _ = runner.run_install_files(
            vec![direct_download_task(dest, url, &payload)],
            TaskProgress::disabled(),
            dest.parent().unwrap(),
        );
        return;
    }
    let _ = do_download(
        "Griffr test",
        &url,
        std::path::Path::new(&dest),
        &griffr_core::to_hex(&Md5::digest(&payload)),
        Some(payload.len() as u64),
        DEFAULT_PROGRESS_BUFFER_BYTES,
        None::<fn(crate::task_pool::download::DownloadProgress)>,
    );
}

#[test]
fn killed_download_process_keeps_resumable_prefix() {
    killed_download_case(false, false);
}

#[test]
fn transaction_download_process_kill_reduces_retained_bytes() {
    let staged = killed_download_case(false, true);
    let direct = killed_download_case(true, true);
    eprintln!("interrupted replacement: staged_allocated={staged} direct_allocated={direct}");
    assert!(staged >= direct + 12 * 1024 * 1024);
}

fn killed_download_case(direct: bool, replace_existing: bool) -> u64 {
    use std::io::Read;
    use std::time::{Duration, Instant};
    let tmp = tempdir().unwrap();
    let dest = tmp.path().join("payload.bin");
    let part_path = make_partial_download_path(&dest).unwrap();
    let part = if direct {
        dest.clone()
    } else {
        part_path.clone()
    };
    let payload = vec![42u8; 16 * 1024 * 1024];
    let size = payload.len() as u64;
    let hash = griffr_core::to_hex(&Md5::digest(&payload));
    if replace_existing {
        direct_install_marker(tmp.path());
        std::fs::write(&dest, vec![21u8; payload.len()]).unwrap();
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let (done_tx, done_rx) = flume::bounded::<()>(1);
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no child request");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("{e}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        socket
            .write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .unwrap();
        socket.write_all(&vec![42u8; 3 * 1024 * 1024]).unwrap();
        let _ = done_rx.recv_timeout(Duration::from_secs(20));
    });
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.env_remove("GRIFFR_TEST_DIRECT_WRITE");
    if direct {
        command.env("GRIFFR_TEST_DIRECT_WRITE", "1");
    }
    let mut child = command
        .args([
            "--exact",
            "task_pool::test::download::tests::interrupted_download_child_process",
        ])
        .env("GRIFFR_TEST_INTERRUPTED_DEST", &dest)
        .env(
            "GRIFFR_TEST_INTERRUPTED_URL",
            format!("http://{address}/payload"),
        )
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let prefix_written = loop {
        if std::fs::metadata(&part).is_ok_and(|m| m.len() >= 1024 * 1024 && m.len() < size) {
            break true;
        }
        if Instant::now() >= deadline || child.try_wait().unwrap().is_some() {
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let kill = child.kill();
    let status = child.wait().unwrap();
    let _ = done_tx.send(());
    server.join().unwrap();
    assert!(prefix_written, "child never wrote prefix: {status}");
    kill.unwrap();
    assert!(!status.success());
    if direct {
        assert!(!part_path.exists());
    } else if replace_existing {
        assert_eq!(std::fs::read(&dest).unwrap(), vec![21u8; payload.len()]);
    } else {
        assert!(!dest.exists());
    }
    let prefix = std::fs::read(&part).unwrap();
    assert!(prefix.len() >= 1024 * 1024);
    assert!(prefix.len() < payload.len());
    assert_eq!(prefix, payload[..prefix.len()]);
    #[cfg(any(windows, target_os = "linux"))]
    let retained = {
        let allocated = allocated_bytes(&part);
        eprintln!(
            "killed expected={size} prefix={} allocated={allocated}",
            prefix.len()
        );
        assert!(allocated <= prefix.len() as u64 + 1024 * 1024);
        allocated
            + if !direct && replace_existing {
                allocated_bytes(&dest)
            } else {
                0
            }
    };
    #[cfg(not(any(windows, target_os = "linux")))]
    let retained = prefix.len() as u64 + if !direct && replace_existing { size } else { 0 };
    let offset = prefix.len();
    let (url, server) = download_test_server(vec![(
        format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {offset}-{}/{size}\r\nConnection: close\r\n\r\n", payload.len()-offset, size-1),
        payload[offset..].to_vec(),
    )]);
    if direct {
        let mut runner = TaskPoolRunner::new(TaskPoolConfig::default()).unwrap();
        let result = runner
            .run_install_files(
                vec![direct_download_task(&dest, url, &payload)],
                TaskProgress::disabled(),
                tmp.path(),
            )
            .unwrap();
        assert_eq!(
            result.metrics.graph.failed_nodes, 0,
            "{:?}",
            result.outcomes
        );
        assert!(crate::read_install_change(tmp.path()).unwrap().is_some());
    } else {
        assert_eq!(
            do_download(
                "Griffr test",
                &url,
                &dest,
                &hash,
                Some(size),
                DEFAULT_PROGRESS_BUFFER_BYTES,
                None::<fn(crate::task_pool::download::DownloadProgress)>
            )
            .unwrap(),
            size
        );
    }
    assert!(server.join().unwrap()[0].contains(&format!("range: bytes={offset}-")));
    assert_eq!(std::fs::read(&dest).unwrap(), payload);
    assert!(!part_path.exists());
    retained
}

#[test]
fn interrupted_download_batch_keeps_written_prefix_under_shared_capacity() {
    let tmp = tempdir().unwrap();
    let count = 8;
    let expected_size = 64 * 1024 * 1024;
    let mut batches = [Vec::new(), Vec::new()];
    let mut servers = Vec::new();
    let mut destinations = Vec::new();
    for i in 0..count {
        let dest = tmp.path().join(format!("payload-{i}.bin"));
        let (url, server) = download_test_server(vec![(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {expected_size}\r\nConnection: close\r\n\r\n"
            ),
            vec![42u8; 3 * 1024 * 1024],
        )]);
        batches[i % 2].push(Task::Download {
            url,
            dest: dest.clone(),
            logical_path: format!("payload-{i}.bin"),
            expected_hash: "00".repeat(16).into(),
            expected_size: Some(expected_size),
            retry_count: 0,
            transfer_class: TransferClass::General,
            archive_repair: None,
            resume: None,
        });
        destinations.push(dest);
        servers.push(server);
    }
    let mut config = TaskPoolConfig {
        network_slots: 2,
        max_retries: 0,
        ..TaskPoolConfig::default()
    };
    config.fit_blocking_pool_for_runners(2);
    let group = TaskPoolRunnerGroup::new(config.clone()).unwrap();
    let mut left = group.runner(config.clone()).unwrap();
    let mut right = group.runner(config).unwrap();
    let [first, second] = batches;
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(move || left.run_batch(first, TaskProgress::disabled()).unwrap());
        let b = scope.spawn(move || right.run_batch(second, TaskProgress::disabled()).unwrap());
        (a.join().unwrap(), b.join().unwrap())
    });
    for server in servers {
        server.join().unwrap();
    }
    assert_eq!(
        a.metrics.graph.failed_nodes + b.metrics.graph.failed_nodes,
        count
    );
    let peak = a
        .metrics
        .global_capacity
        .global_network_peak
        .max(b.metrics.global_capacity.global_network_peak);
    assert!((1..=2).contains(&peak));
    let mut prefix_bytes = 0;
    #[cfg(any(windows, target_os = "linux"))]
    let mut allocated = 0;
    for dest in destinations {
        assert!(!dest.exists());
        let part = make_partial_download_path(&dest).unwrap();
        let prefix = std::fs::read(&part).unwrap();
        assert!(!prefix.is_empty());
        assert!(prefix.iter().all(|&byte| byte == 42));
        assert!(prefix.len() <= 3 * 1024 * 1024);
        prefix_bytes += prefix.len() as u64;
        #[cfg(any(windows, target_os = "linux"))]
        {
            allocated += allocated_bytes(&part);
        }
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        eprintln!("batch target_bytes={} prefix_bytes={prefix_bytes} allocated_bytes={allocated} shared_network_peak={peak}", expected_size * count as u64);
        assert!(allocated <= prefix_bytes + count as u64 * 1024 * 1024);
    }
    assert!(prefix_bytes > 0);
}

#[test]
fn repair_verification_retires_partial_but_read_only_verification_does_not() {
    let tmp = tempdir().unwrap();
    let mut readonly = Vec::new();
    let mut repairs = Vec::new();
    let mut parts = Vec::new();
    for i in 0..4 {
        let dest = tmp.path().join(format!("valid-{i}.bin"));
        let part = make_partial_download_path(&dest).unwrap();
        std::fs::write(&dest, b"valid").unwrap();
        std::fs::write(&part, b"stale").unwrap();
        let expected_hash = crate::ContentHash::from(griffr_core::to_hex(&Md5::digest(b"valid")));
        readonly.push(Task::Verify {
            path: dest.clone(),
            logical_path: format!("valid-{i}.bin"),
            expected_hash: expected_hash.clone(),
            expected_size: Some(5),
            on_fail: None,
        });
        let spec = FileEnsureTask {
            dest,
            logical_path: format!("valid-{i}.bin"),
            expected_hash,
            expected_size: 5,
            source_candidates: Vec::new(),
            download_url: Some("http://127.0.0.1:1/not-needed".to_string()),
            allow_copy_fallback: false,
            copy_only: false,
            prefer_reuse: false,
            retry_count: 0,
            transfer_class: TransferClass::General,
            archive_repair: None,
        };
        repairs.push(if i == 3 {
            Task::ensure_file_metadata(spec)
        } else {
            Task::ensure_file(spec)
        });
        parts.push(part);
    }
    assert_eq!(
        run_tasks(readonly, TaskPoolConfig::default())
            .unwrap()
            .metrics
            .graph
            .failed_nodes,
        0
    );
    assert!(parts.iter().all(|part| part.exists()));
    assert_eq!(
        run_tasks(repairs, TaskPoolConfig::default())
            .unwrap()
            .metrics
            .graph
            .failed_nodes,
        0
    );
    assert!(parts.iter().all(|part| !part.exists()));
}

#[test]
fn direct_download_replaces_link_without_staging_or_mutating_source() {
    use crate::task_pool::download::do_prepared_download;
    use crate::task_pool::DownloadResumeState;
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("other-install.bin");
    let dest = tmp.path().join("payload.bin");
    std::fs::write(&source, b"old").unwrap();
    std::fs::hard_link(&source, &dest).unwrap();
    let payload = b"new-data";
    let hash = crate::ContentHash::from(griffr_core::to_hex(&Md5::digest(payload)));
    let (url, server) = download_test_server(vec![(
        format!(
            "HTTP/1.1 200 OK
Content-Length: {}
Connection: close

",
            payload.len()
        ),
        payload.to_vec(),
    )]);
    let runtime = compio::runtime::Runtime::new().unwrap();
    let proof = runtime
        .block_on(do_prepared_download(
            "Griffr test",
            &url,
            &dest,
            &dest,
            "payload.bin",
            &hash,
            Some(payload.len() as u64),
            DownloadResumeState::new(0, hash.hasher()),
            DEFAULT_PROGRESS_BUFFER_BYTES,
            None::<fn(crate::task_pool::download::DownloadProgress)>,
        ))
        .unwrap();
    server.join().unwrap();
    assert!(proof.is_current());
    assert_eq!(std::fs::read(&dest).unwrap(), payload);
    assert_eq!(std::fs::read(&source).unwrap(), b"old");
    assert!(!make_partial_download_path(&dest).unwrap().exists());
}

fn direct_download_task(dest: &std::path::Path, url: String, payload: &[u8]) -> Task {
    Task::Download {
        url,
        dest: dest.to_path_buf(),
        logical_path: "payload.bin".into(),
        expected_hash: crate::ContentHash::from(griffr_core::to_hex(&Md5::digest(payload))),
        expected_size: Some(payload.len() as u64),
        retry_count: 0,
        transfer_class: TransferClass::General,
        archive_repair: None,
        resume: None,
    }
}

#[test]
fn transaction_download_resumes_at_destination_and_leaves_no_part() {
    let temp = tempdir().unwrap();
    direct_install_marker(temp.path());
    let dest = temp.path().join("payload.bin");
    let payload = b"hello world";
    std::fs::write(&dest, &payload[..5]).unwrap();
    let (url, server) = download_test_server(vec![(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: 6\r\nContent-Range: bytes 5-10/11\r\nConnection: close\r\n\r\n".to_string(),
        payload[5..].to_vec(),
    )]);
    let mut runner = TaskPoolRunner::new(TaskPoolConfig::default()).unwrap();
    let result = runner
        .run_install_files(
            vec![direct_download_task(&dest, url, payload)],
            TaskProgress::disabled(),
            temp.path(),
        )
        .unwrap();
    assert_eq!(
        result.metrics.graph.failed_nodes, 0,
        "{:?}",
        result.outcomes
    );
    assert!(server.join().unwrap()[0].contains("range: bytes=5-"));
    assert_eq!(std::fs::read(&dest).unwrap(), payload);
    assert!(!make_partial_download_path(&dest).unwrap().exists());
    assert!(crate::read_install_change(temp.path()).unwrap().is_some());
}

#[test]
fn transaction_download_restarts_wrong_prefix_or_ignored_range() {
    for ignore_range in [false, true] {
        let temp = tempdir().unwrap();
        direct_install_marker(temp.path());
        let dest = temp.path().join("payload.bin");
        let payload = b"hello world";
        std::fs::write(&dest, b"wrong").unwrap();
        let full_header =
            "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n".to_string();
        let partial_header = "HTTP/1.1 206 Partial Content\r\nContent-Length: 6\r\nContent-Range: bytes 5-10/11\r\nConnection: close\r\n\r\n".to_string();
        let (url, server) = download_test_server(vec![
            if ignore_range {
                (full_header.clone(), payload.to_vec())
            } else {
                (partial_header, payload[5..].to_vec())
            },
            (full_header, payload.to_vec()),
        ]);
        let mut runner = TaskPoolRunner::new(TaskPoolConfig {
            max_retries: 1,
            ..TaskPoolConfig::default()
        })
        .unwrap();
        let result = runner
            .run_install_files(
                vec![direct_download_task(&dest, url, payload)],
                TaskProgress::disabled(),
                temp.path(),
            )
            .unwrap();
        assert_eq!(
            result.metrics.graph.failed_nodes, 0,
            "{:?}",
            result.outcomes
        );
        let requests = server.join().unwrap();
        assert!(requests[0].contains("range: bytes=5-"));
        assert!(!requests[1].contains("range: bytes="));
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
        assert!(!make_partial_download_path(&dest).unwrap().exists());
    }
}

#[test]
fn transaction_download_detaches_shared_short_destination() {
    let temp = tempdir().unwrap();
    direct_install_marker(temp.path());
    let dest = temp.path().join("payload.bin");
    let peer = temp.path().join("peer.bin");
    std::fs::write(&peer, b"old").unwrap();
    std::fs::hard_link(&peer, &dest).unwrap();
    let payload = b"hello world";
    let (url, server) = download_test_server(vec![(
        "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n".to_string(),
        payload.to_vec(),
    )]);
    let mut runner = TaskPoolRunner::new(TaskPoolConfig::default()).unwrap();
    let result = runner
        .run_install_files(
            vec![direct_download_task(&dest, url, payload)],
            TaskProgress::disabled(),
            temp.path(),
        )
        .unwrap();
    assert_eq!(
        result.metrics.graph.failed_nodes, 0,
        "{:?}",
        result.outcomes
    );
    assert!(!server.join().unwrap()[0].contains("range: bytes="));
    assert_eq!(std::fs::read(&dest).unwrap(), payload);
    assert_eq!(std::fs::read(&peer).unwrap(), b"old");
    assert!(!make_partial_download_path(&dest).unwrap().exists());
}

#[test]
fn direct_download_batch_requires_install_marker() {
    let temp = tempdir().unwrap();
    let dest = temp.path().join("payload.bin");
    std::fs::write(&dest, b"old").unwrap();
    let mut runner = TaskPoolRunner::new(TaskPoolConfig::default()).unwrap();
    assert!(runner
        .run_install_files(
            vec![direct_download_task(
                &dest,
                "http://127.0.0.1:1/unused".into(),
                b"new-data"
            )],
            TaskProgress::disabled(),
            temp.path()
        )
        .is_err());
    assert_eq!(std::fs::read(&dest).unwrap(), b"old");
}
