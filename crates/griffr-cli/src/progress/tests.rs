use super::*;
fn hide_group(bar: &StepProgress) {
    bar.multi
        .as_ref()
        .expect("grouped progress")
        .set_draw_target(ProgressDrawTarget::hidden());
}

#[test]
fn count_and_byte_progress_keep_independent_units() {
    let progress = CountAndByteProgress::new("verify", "repair.download", false);
    hide_group(&progress.count);
    let count_lane = ProgressLane::INTEGRITY_VERIFY;
    let byte_lane = ProgressLane::INTEGRITY_DOWNLOAD;
    let session = progress.start(count_lane, byte_lane);
    let sender = session.sender();

    sender.emit(ProgressUpdate::Started {
        lane: count_lane,
        unit: ProgressUnit::Items,
        total: Some(10),
    });
    sender.emit(ProgressUpdate::Advanced {
        lane: count_lane,
        finished: 1,
        total: Some(10),
        item: Some("a.bin".to_string()),
    });
    sender.emit(ProgressUpdate::Started {
        lane: byte_lane,
        unit: ProgressUnit::Bytes,
        total: Some(128),
    });
    sender.emit(ProgressUpdate::Advanced {
        lane: byte_lane,
        finished: 64,
        total: Some(128),
        item: Some("b.bin".to_string()),
    });
    drop(sender);
    session.finish();

    assert_eq!(progress.count.bar.position(), 1);
    assert_eq!(progress.count.bar.length(), Some(10));
    assert_eq!(progress.bytes.bar.position(), 64);
    assert_eq!(progress.bytes.bar.length(), Some(128));
}

#[test]
fn archive_progress_keeps_download_and_extract_separate() {
    let routes = LaneProgress::routes("install", "install.download", false);
    let download_lane = ProgressLane::ARCHIVE_DOWNLOAD;
    let extract_lane = ProgressLane::ARCHIVE_EXTRACT;
    let bar = |lane| {
        routes
            .iter()
            .find(|route| route.lane == lane)
            .unwrap()
            .bar
            .clone()
    };
    let download = bar(download_lane);
    let extract = bar(extract_lane);
    let progress = LaneProgress::spawn(routes);
    let sender = progress.sender();

    sender.emit(ProgressUpdate::Advanced {
        lane: download_lane,
        finished: 50,
        total: Some(100),
        item: Some("pack.001".to_string()),
    });
    sender.emit(ProgressUpdate::Advanced {
        lane: extract_lane,
        finished: 20,
        total: Some(200),
        item: Some("pack".to_string()),
    });
    drop(sender);
    progress.finish();

    assert_eq!(download.bar.position(), 50);
    assert_eq!(download.bar.length(), Some(100));
    assert_eq!(extract.bar.position(), 20);
    assert_eq!(extract.bar.length(), Some(200));
}

#[test]
fn incomplete_progress_uses_floor_percentage() {
    assert_eq!(display_percent(13_310, 13_315), 99);
    assert_eq!(display_percent(13_314, 13_315), 99);
    assert_eq!(display_percent(13_315, 13_315), 100);
}

#[test]
fn rendered_prefix_never_rounds_an_incomplete_count_to_100() {
    let progress = StepProgress::new("verify", false);
    progress.update_count(13_310, 13_315, "");
    assert_eq!(progress.bar.position(), 13_310);
    assert_eq!(progress.bar.length(), Some(13_315));
    assert_eq!(progress.bar.prefix(), " 99%");

    progress.update_count(13_315, 13_315, "");
    assert_eq!(progress.bar.prefix(), "100%");
}

#[test]
fn failed_progress_is_terminal_and_keeps_observed_position() {
    let progress = CountAndByteProgress::new("verify", "repair.download", false);
    hide_group(&progress.bytes);
    let lane = ProgressLane::INTEGRITY_DOWNLOAD;
    let session = progress.start(ProgressLane::INTEGRITY_VERIFY, lane);
    let sender = session.sender();
    sender.emit(ProgressUpdate::Advanced {
        lane,
        finished: 32,
        total: Some(128),
        item: None,
    });
    sender.emit(ProgressUpdate::Failed {
        lane,
        item: None,
        reason: "download failed after retries".to_owned(),
    });
    drop(sender);
    session.finish();
    progress.finish();
    assert_eq!(progress.bytes.bar.position(), 32);
    assert!(progress.bytes.bar.message().contains("failed"));
    assert!(!progress.bytes.bar.message().contains("done"));
}
