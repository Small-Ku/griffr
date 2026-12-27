use super::*;
use std::sync::atomic::AtomicU64;
fn start_test_http_channel(
    routes: HashMap<String, Vec<u8>>,
) -> (
    String,
    Arc<Mutex<HashMap<String, usize>>>,
    Arc<AtomicBool>,
    Arc<AtomicU64>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind test channel");
    listener
        .set_nonblocking(true)
        .expect("set nonblocking test channel");
    let addr = listener.local_addr().expect("channel addr");
    let hits = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let bytes = Arc::new(AtomicU64::new(0));
    let bytes_thread = Arc::clone(&bytes);
    let hits_thread = Arc::clone(&hits);
    let stop_thread = Arc::clone(&stop);

    thread::spawn(move || {
        while !stop_thread.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buf = [0u8; 4096];
                    let read = stream.read(&mut buf).unwrap_or(0);
                    if read == 0 {
                        continue;
                    }
                    let req = String::from_utf8_lossy(&buf[..read]);
                    let first_line = req.lines().next().unwrap_or_default();
                    let path = first_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();

                    {
                        let mut guard = hits_thread.lock().unwrap();
                        *guard.entry(path.clone()).or_insert(0) += 1;
                    }

                    if let Some(body) = routes.get(&path) {
                        let range = req.lines().find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("range: bytes=")
                                .and_then(|value| value.split_once('-'))
                                .and_then(|(start, end)| {
                                    Some((
                                        start.trim().parse::<usize>().ok()?,
                                        end.trim().parse::<usize>().ok()?,
                                    ))
                                })
                        });
                        if let Some((start, end)) = range {
                            let start = start.min(body.len());
                            let end = end.min(body.len().saturating_sub(1));
                            let response_body = if start <= end {
                                &body[start..=end]
                            } else {
                                &body[0..0]
                            };
                            let header = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                                response_body.len(), start, end, body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            if stream.write_all(response_body).is_ok() {
                                bytes_thread
                                    .fetch_add(response_body.len() as u64, Ordering::Relaxed);
                            }
                        } else {
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            if stream.write_all(body).is_ok() {
                                bytes_thread.fetch_add(body.len() as u64, Ordering::Relaxed);
                            }
                        }
                    } else {
                        let body = b"not found";
                        let header = format!(
                                "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    (format!("http://{}", addr), hits, stop, bytes)
}

#[compio::test]
async fn download_and_extract_archives_recovers_partial_part_on_rerun() {
    let tmp = tempdir().unwrap();
    let install_path = tmp.path().join("install");
    let download_dir = griffr_runtime::griffr_archives_path(&install_path);
    std::fs::create_dir_all(&download_dir).unwrap();
    std::fs::create_dir_all(&install_path).unwrap();

    let zip_path = tmp.path().join("bundle.zip");
    let file = std::fs::File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file("payload.txt", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"cli updater recovery").unwrap();
    zip.finish().unwrap();
    let zip_bytes = std::fs::read(&zip_path).unwrap();

    let split_at = (zip_bytes.len() / 2).max(1);
    let part1 = zip_bytes[..split_at].to_vec();
    let part2 = zip_bytes[split_at..].to_vec();
    assert!(!part2.is_empty());

    // Simulate interrupted prior run:
    // - part1 fully downloaded and valid
    // - part2 truncated/corrupted
    let part1_name = "bundle.zip.001";
    let part2_name = "bundle.zip.002";
    std::fs::write(download_dir.join(part1_name), &part1).unwrap();
    std::fs::write(
        download_dir.join(part2_name),
        &part2[..(part2.len() / 2).max(1)],
    )
    .unwrap();

    let mut routes = HashMap::new();
    routes.insert(format!("/{}", part1_name), part1.clone());
    routes.insert(format!("/{}", part2_name), part2.clone());
    let (base_url, hits, stop, _bytes) = start_test_http_channel(routes);

    let archives = vec![
        PackFile {
            url: format!("{}/{}", base_url, part1_name),
            md5: griffr_core::to_hex(&md5::Md5::digest(&part1)),
            package_size: part1.len().to_string(),
        },
        PackFile {
            url: format!("{}/{}", base_url, part2_name),
            md5: griffr_core::to_hex(&md5::Md5::digest(&part2)),
            package_size: part2.len().to_string(),
        },
    ];

    let opts = test_global_options();

    let pool_cfg = TaskPoolConfig::with_progress_buffers(
        opts.extraction_progress_buffer_bytes,
        opts.download_progress_buffer_bytes,
    );
    let mut pool_runner = TaskPoolRunner::new(pool_cfg).unwrap();
    let marker = griffr_runtime::InstallChangeState::new(
        griffr_runtime::InstallChangeKind::Update,
        griffr_runtime::InstallChangeSource::PatchArchive,
        griffr_core::GameTarget::hypergryph(
            griffr_core::GameId::ENDFIELD,
            griffr_core::RegionId::Cn,
            griffr_core::ChannelPair::parse(griffr_core::RegionId::Cn, None, None).unwrap(),
        )
        .unwrap(),
        Some("1".into()),
        "2",
        None,
        Vec::new(),
        false,
    );
    griffr_runtime::start_install_change(&install_path, &marker).unwrap();
    let result = download_and_extract_archives(
        &archives,
        &install_path,
        "patch",
        false,
        None,
        &griffr_runtime::PatchApplyOptions::default(),
        griffr_runtime::task_pool::archive_expected_files(Vec::new()),
        Vec::new(),
        &[],
        false,
        &opts,
        &mut pool_runner,
    )
    .await;
    stop.store(true, Ordering::Release);
    let archive_result = result.unwrap();
    assert!(archive_result
        .modified_paths
        .iter()
        .any(|path| path == "payload.txt"));

    let guard = hits.lock().unwrap();
    assert_eq!(
        guard.get(&format!("/{}", part1_name)).copied().unwrap_or(0),
        0,
        "valid part should be reused and skipped"
    );
    assert!(
        guard.get(&format!("/{}", part2_name)).copied().unwrap_or(0) >= 1,
        "truncated part should be fetched through one or more exact range requests"
    );
    drop(guard);

    let extracted = std::fs::read_to_string(install_path.join("payload.txt")).unwrap();
    assert_eq!(extracted, "cli updater recovery");
}

#[compio::test]
async fn download_and_extract_archives_applies_delete_files_manifest() {
    let tmp = tempdir().unwrap();
    let install_path = tmp.path().join("install");
    std::fs::create_dir_all(install_path.join("Endfield_Data/Plugins/x86_64")).unwrap();
    std::fs::write(
        install_path.join("Endfield_Data/Plugins/x86_64/libHAPI.dll"),
        b"obsolete",
    )
    .unwrap();

    let zip_path = tmp.path().join("bundle.zip");
    let file = std::fs::File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file("payload.txt", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"updated payload").unwrap();
    zip.start_file("delete_files.txt", FileOptions::<()>::default())
        .unwrap();
    zip.write_all(b"Endfield_Data/Plugins/x86_64/libHAPI.dll\n")
        .unwrap();
    zip.finish().unwrap();
    let zip_bytes = std::fs::read(&zip_path).unwrap();

    let part_name = "bundle.zip.001";
    let mut routes = HashMap::new();
    routes.insert(format!("/{}", part_name), zip_bytes.clone());
    let (base_url, _hits, stop, _bytes) = start_test_http_channel(routes);

    let archives = vec![PackFile {
        url: format!("{}/{}", base_url, part_name),
        md5: griffr_core::to_hex(&md5::Md5::digest(&zip_bytes)),
        package_size: zip_bytes.len().to_string(),
    }];

    let opts = test_global_options();
    let pool_cfg = TaskPoolConfig::with_progress_buffers(
        opts.extraction_progress_buffer_bytes,
        opts.download_progress_buffer_bytes,
    );
    let mut pool_runner = TaskPoolRunner::new(pool_cfg).unwrap();

    let marker = griffr_runtime::InstallChangeState::new(
        griffr_runtime::InstallChangeKind::Update,
        griffr_runtime::InstallChangeSource::PatchArchive,
        griffr_core::GameTarget::hypergryph(
            griffr_core::GameId::ENDFIELD,
            griffr_core::RegionId::Cn,
            griffr_core::ChannelPair::parse(griffr_core::RegionId::Cn, None, None).unwrap(),
        )
        .unwrap(),
        Some("1".into()),
        "2",
        None,
        Vec::new(),
        false,
    );
    griffr_runtime::start_install_change(&install_path, &marker).unwrap();
    let result = download_and_extract_archives(
        &archives,
        &install_path,
        "patch",
        false,
        None,
        &griffr_runtime::PatchApplyOptions::default(),
        griffr_runtime::task_pool::archive_expected_files(Vec::new()),
        Vec::new(),
        &[],
        false,
        &opts,
        &mut pool_runner,
    )
    .await;
    stop.store(true, Ordering::Release);
    let archive_result = result.unwrap();
    assert!(archive_result
        .modified_paths
        .iter()
        .any(|path| path == "payload.txt"));

    assert_eq!(
        std::fs::read_to_string(install_path.join("payload.txt")).unwrap(),
        "updated payload"
    );
    assert!(!install_path
        .join("Endfield_Data/Plugins/x86_64/libHAPI.dll")
        .exists());
    assert!(!install_path.join("delete_files.txt").exists());
}

#[test]
fn patch_delete_list_reads_only_control_ranges() {
    let temp = tempdir().unwrap();
    let install = temp.path().join("install");
    let cache = griffr_runtime::griffr_archives_path(&install);
    std::fs::create_dir_all(&cache).unwrap();
    let part_name = "patch.zip.001";
    // A control read must not verify, overwrite or remove a retained volume.
    std::fs::write(cache.join(part_name), b"retained volume").unwrap();
    std::fs::write(install.join("old.bin"), b"old").unwrap();
    for with_list in [true, false] {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let stored =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        if with_list {
            zip.start_file("delete_files.txt", stored).unwrap();
            zip.write_all(b"old.bin\n").unwrap();
        }
        // Invalid patch.json proves the reader does not parse patch payload controls.
        zip.start_file("patch.json", stored).unwrap();
        zip.write_all(b"not a patch manifest").unwrap();
        zip.start_file("payload.bin", stored).unwrap();
        zip.write_all(&vec![7u8; 4 * 1024 * 1024]).unwrap();
        let archive = zip.finish().unwrap().into_inner();
        let size = archive.len().to_string();
        let hash = griffr_core::to_hex(&md5::Md5::digest(&archive));
        let (base, _, stop, served) =
            start_test_http_channel(HashMap::from([(format!("/{part_name}"), archive)]));
        let url = format!("{base}/{part_name}");
        let patch = PatchInfo {
            url: url.clone(),
            md5: hash.clone(),
            file_id: "fixture".into(),
            cd_key: None,
            patches: vec![PackFile {
                url,
                md5: hash,
                package_size: size.clone(),
            }],
            total_size: size.clone(),
            package_size: size,
        };
        let mut runner = TaskPoolRunner::new(TaskPoolConfig::default()).unwrap();
        let paths = read_patch_delete_paths(&patch, &install, &mut runner);
        stop.store(true, Ordering::Release);
        assert_eq!(
            paths.unwrap(),
            if with_list {
                vec![std::path::PathBuf::from("old.bin")]
            } else {
                Vec::new()
            }
        );
        let bytes = served.load(Ordering::Relaxed);
        assert!(bytes < 512 * 1024, "unexpected control transfer {bytes}");
        eprintln!("DELETE_LIST_RANGE has_list={with_list} transfer={bytes}");
        assert_eq!(
            std::fs::read(cache.join(part_name)).unwrap(),
            b"retained volume"
        );
        assert!(install.join("old.bin").exists());
        assert!(!install.join("payload.bin").exists());
        assert!(!install.join("patch.json").exists());
    }
}

#[test]
fn missing_persistent_copy_source_falls_back_to_network() {
    use griffr_runtime::task_pool::{
        FileEnsureTask, Task, TaskOutcome, TaskProgress, TransferClass,
    };

    let tmp = tempdir().unwrap();
    let bytes = b"persistent-resource";
    let (url, hits, stop, served) = start_test_http_channel(HashMap::from([(
        "/resource.bin".to_string(),
        bytes.to_vec(),
    )]));
    let dest = tmp.path().join("Persistent/VFS/resource.bin");
    let mut runner = TaskPoolRunner::new(TaskPoolConfig::default()).unwrap();
    let result = runner
        .run_batch(
            vec![Task::ensure_file(FileEnsureTask {
                dest: dest.clone(),
                logical_path: "VFS/resource.bin".into(),
                expected_hash: griffr_runtime::ContentHash::from(griffr_core::to_hex(
                    &md5::Md5::digest(bytes),
                )),
                expected_size: bytes.len() as u64,
                source_candidates: vec![tmp.path().join("StreamingAssets/VFS/resource.bin")],
                download_url: Some(format!("{url}/resource.bin")),
                allow_copy_fallback: true,
                copy_only: true,
                prefer_reuse: false,
                retry_count: 0,
                transfer_class: TransferClass::Vfs,
                archive_repair: None,
            })],
            TaskProgress::new(griffr_runtime::ProgressSender::disabled()),
        )
        .unwrap();
    stop.store(true, Ordering::Release);
    assert_eq!(
        result.metrics.graph.failed_nodes, 0,
        "{:?}",
        result.outcomes
    );
    assert_eq!(result.metrics.graph.cancelled_nodes, 0);
    assert!(result
        .outcomes
        .iter()
        .any(|event| matches!(event, TaskOutcome::Downloaded { .. })));
    assert_eq!(std::fs::read(dest).unwrap(), bytes);
    assert_eq!(hits.lock().unwrap().get("/resource.bin"), Some(&1));
    assert_eq!(served.load(Ordering::Relaxed), bytes.len() as u64);
}

#[test]
fn patch_range_transfer_tracks_remaining_payloads() {
    use griffr_runtime::task_pool::{
        ArchivePart, ArchiveRetention, ArchiveSource, Task, TaskOutcome, TaskProgress,
    };

    const FILES: usize = 64;
    const SIZE: usize = 256 * 1024;
    let tmp = tempdir().unwrap();
    let archive_path = tmp.path().join("patch.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive_path).unwrap());
    let stored = FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
    let mut files = Vec::new();
    let mut payloads = Vec::new();
    for index in 0..FILES {
        let name = format!("VFS/{index:03}.bin");
        let bytes = vec![index as u8; SIZE];
        let md5 = griffr_core::to_hex(&md5::Md5::digest(&bytes));
        files.push(serde_json::json!({
            "name": name, "md5": md5, "size": SIZE,
            "local_path": format!("files/{name}"),
        }));
        zip.start_file(format!("vfs_files/files/{name}"), stored)
            .unwrap();
        zip.write_all(&bytes).unwrap();
        payloads.push((name, bytes));
    }
    zip.start_file("patch.json", stored).unwrap();
    zip.write_all(
        &serde_json::to_vec(&serde_json::json!({
            "version":"2", "vfs_base_path":"", "files":files,
        }))
        .unwrap(),
    )
    .unwrap();
    zip.start_file("game_files", stored).unwrap();
    zip.write_all(&vec![0u8; 1024 * 1024]).unwrap();
    zip.finish().unwrap();
    let archive = std::fs::read(archive_path).unwrap();
    let archive_size = archive.len() as u64;
    let archive_md5 = griffr_core::to_hex(&md5::Md5::digest(&archive));
    let (url, _hits, stop, served) =
        start_test_http_channel(HashMap::from([("/patch.zip.001".to_string(), archive)]));

    let mut full_transfer = None;
    for (slots, present) in [(1, 0), (1, 48), (4, 0), (4, 48)] {
        let root = tmp.path().join(format!("case-{slots}-{present}"));
        let cache = griffr_runtime::griffr_archives_path(&root);
        std::fs::create_dir_all(root.join("VFS")).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(root.join("game_files"), b"committed baseline").unwrap();
        for (name, bytes) in payloads.iter().take(present) {
            std::fs::write(root.join(name), bytes).unwrap();
        }
        let mut config = TaskPoolConfig {
            cpu_slots: slots,
            network_slots: slots,
            ..Default::default()
        };
        config.fit_blocking_pool();
        let mut runner = TaskPoolRunner::new(config).unwrap();
        let before = served.load(Ordering::Relaxed);
        let start = std::time::Instant::now();
        let result = runner
            .run_batch(
                vec![Task::OpenArchive {
                    action: griffr_runtime::task_pool::ArchiveAction::Extract,
                    base_name: "patch".into(),
                    source: ArchiveSource::Remote(vec![ArchivePart {
                        sequence: 1,
                        url: format!("{url}/patch.zip.001"),
                        dest: cache.join("patch.zip.001"),
                        logical_path: "patch.zip.001".into(),
                        expected_md5: archive_md5.clone(),
                        expected_size: archive_size,
                    }]),
                    dest: root.clone(),
                    retention: ArchiveRetention::Ephemeral,
                    password: None,
                    patch_options: Default::default(),
                    expected_files: griffr_runtime::task_pool::archive_expected_files(Vec::new()),
                    excluded_commit_paths: Arc::new(
                        crate::commands::archive_graph::protected_archive_paths(),
                    ),
                }],
                TaskProgress::new(griffr_runtime::ProgressSender::disabled()),
            )
            .unwrap();
        let elapsed = start.elapsed();
        let transfer = served.load(Ordering::Relaxed) - before;
        assert_eq!(
            result.metrics.graph.failed_nodes, 0,
            "{:?}",
            result.outcomes
        );
        assert_eq!(result.metrics.graph.cancelled_nodes, 0);
        let report = result
            .outcomes
            .iter()
            .find_map(|event| match event {
                TaskOutcome::ArchiveCheck { report, .. } => Some(report),
                _ => None,
            })
            .expect("patch check");
        assert_eq!(
            report.planned_extract_bytes,
            ((FILES - present) * SIZE) as u64
        );
        assert_eq!(
            std::fs::read(root.join("game_files")).unwrap(),
            b"committed baseline"
        );
        for (name, bytes) in &payloads {
            assert_eq!(&std::fs::read(root.join(name)).unwrap(), bytes, "{name}");
        }
        let cap = &result.metrics.global_capacity;
        assert!(cap.global_network_peak <= cap.network_capacity);
        assert!(cap.global_cpu_peak <= cap.cpu_capacity);
        eprintln!("PATCH_RANGE_ABLATION slots={slots} present={present}/{FILES} archive={archive_size} transfer={transfer} staged={} peak_install={} elapsed_ms={} nodes={} cpu_peak={} network_peak={}",
            report.planned_extract_bytes, report.estimated_install_peak_bytes, elapsed.as_millis(),
            result.metrics.graph.total_nodes, cap.global_cpu_peak, cap.global_network_peak);
        if present == 0 {
            full_transfer = Some(transfer);
        } else {
            assert!(
                transfer < full_transfer.unwrap(),
                "already-correct files must reduce transfer"
            );
        }
    }
    stop.store(true, Ordering::Release);
}
