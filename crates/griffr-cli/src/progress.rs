//! Progress bar implementation using indicatif.

use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use griffr_runtime::{
    ProgressLane, ProgressReceiver, ProgressSender, ProgressUnit, ProgressUpdate,
};
use indicatif::{HumanBytes, MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};

mod activity;

pub use activity::ActivityProgress;

/// Lightweight per-step progress bar.
#[derive(Clone)]
pub struct StepProgress {
    bar: ProgressBar,
    label: String,
    verbose: bool,
    started: Arc<AtomicBool>,
    terminal: Arc<AtomicBool>,
    plain: bool,
    last_plain: Arc<AtomicU64>,
    multi: Option<Arc<MultiProgress>>,
    multi_index: Option<usize>,
}

impl StepProgress {
    pub fn new(label: impl Into<String>, verbose: bool) -> Self {
        let bar = ProgressBar::new(0);
        bar.set_draw_target(ProgressDrawTarget::hidden());
        Self::from_bar(bar, label, verbose, None, None)
    }

    fn new_in(
        multi: Arc<MultiProgress>,
        index: usize,
        label: impl Into<String>,
        verbose: bool,
    ) -> Self {
        let bar = ProgressBar::new(0);
        bar.set_draw_target(ProgressDrawTarget::hidden());
        Self::from_bar(bar, label, verbose, Some(multi), Some(index))
    }

    fn from_bar(
        bar: ProgressBar,
        label: impl Into<String>,
        verbose: bool,
        multi: Option<Arc<MultiProgress>>,
        multi_index: Option<usize>,
    ) -> Self {
        bar.set_style(
            ProgressStyle::default_bar()
                .template("{msg} [{bar:40.cyan/blue}] {pos}/{len} {prefix}")
                .unwrap()
                .progress_chars("#>-"),
        );
        Self {
            bar,
            label: label.into(),
            verbose,
            started: Arc::new(AtomicBool::new(false)),
            terminal: Arc::new(AtomicBool::new(false)),
            plain: !std::io::stderr().is_terminal(),
            last_plain: Arc::new(AtomicU64::new(u64::MAX)),
            multi,
            multi_index,
        }
    }

    pub fn update_count(&self, finished: usize, total: usize, file: &str) {
        if crate::ui::is_quiet() || total == 0 {
            return;
        }
        let finished = finished.min(total);
        self.ensure_started(total as u64);
        self.bar.set_prefix(format!(
            "{:>3}%",
            display_percent(finished as u64, total as u64)
        ));

        let should_refresh = self.verbose
            || total <= 20
            || finished <= 3
            || finished == total
            || finished.is_multiple_of(10);
        if !should_refresh {
            return;
        }

        if self.plain {
            let finished = finished as u64;
            let total = total as u64;
            let marker = if self.verbose {
                finished
            } else {
                finished
                    .saturating_mul(100)
                    .checked_div(total)
                    .map(|pct| (pct / 5) * 5)
                    .unwrap_or(0)
            };
            if self.last_plain.swap(marker, Ordering::AcqRel) != marker {
                if self.verbose && !file.is_empty() {
                    eprintln!("{}: {}/{} {}", self.label, finished, total, file);
                } else {
                    eprintln!("{}: {}/{}", self.label, finished, total);
                }
            }
            self.bar.set_position(finished);
            return;
        }
        if self.verbose && !file.is_empty() {
            self.bar
                .set_message(format!("{} {}", self.label.as_str(), file));
        } else {
            self.bar.set_message(self.label.clone());
        }
        self.bar.set_position(finished as u64);
    }

    pub fn update_bytes(&self, finished: u64, total: u64, file: &str) {
        if crate::ui::is_quiet() {
            return;
        }
        let total = total.max(1);
        self.ensure_started(total);

        let clamped = finished.min(total);
        self.bar
            .set_prefix(format!("{:>3}%", display_percent(clamped, total)));
        if self.plain {
            let bucket = ((clamped.saturating_mul(100) / total) / 5) * 5;
            if self.last_plain.swap(bucket, Ordering::AcqRel) != bucket {
                if self.verbose && !file.is_empty() {
                    eprintln!(
                        "{}: {}/{} {}",
                        self.label,
                        HumanBytes(clamped),
                        HumanBytes(total),
                        file
                    );
                } else {
                    eprintln!(
                        "{}: {}/{}",
                        self.label,
                        HumanBytes(clamped),
                        HumanBytes(total)
                    );
                }
            }
            self.bar.set_position(clamped);
            return;
        }
        if self.verbose {
            self.bar.set_message(format!(
                "{} {} ({}/{})",
                self.label,
                file,
                HumanBytes(clamped),
                HumanBytes(total)
            ));
        } else {
            self.bar.set_message(format!(
                "{} {}/{}",
                self.label,
                HumanBytes(clamped),
                HumanBytes(total)
            ));
        }
        self.bar.set_position(clamped);
    }

    pub fn finish(&self) {
        self.finish_with_status(None);
    }

    fn finish_with_status(&self, failure: Option<&str>) {
        if crate::ui::is_quiet()
            || !self.started.load(Ordering::Acquire)
            || self.terminal.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let done = self.bar.position();
        let total = self.bar.length().unwrap_or(done);
        let status = if failure.is_some() { "failed" } else { "done" };
        let message = format!("{} {} ({}/{})", self.label, status, done, total);
        if self.plain {
            eprintln!("{message}");
        }
        // Abandon preserves the observed position; finish_with_message forces
        // the position to the target even when work failed.
        if failure.is_some() {
            self.bar.abandon_with_message(message);
        } else {
            self.bar.finish_with_message(message);
        }
    }

    fn ensure_started(&self, total: u64) {
        if !self.started.swap(true, Ordering::AcqRel) {
            if self.plain {
                self.bar.set_length(total);
                return;
            }
            if let Some(multi) = &self.multi {
                let index = self.multi_index.expect("grouped progress index");
                let _ = multi.insert(index, self.bar.clone());
            } else {
                self.bar
                    .set_draw_target(ProgressDrawTarget::stderr_with_hz(20));
            }
            self.bar.enable_steady_tick(Duration::from_millis(120));
        }
        if self.bar.length() != Some(total) {
            self.bar.set_length(total);
        }
    }
}

/// Return a display percentage without rounding an incomplete operation up to
/// 100%. The terminal must not claim completion before the final item or byte
/// has been committed.
fn display_percent(finished: u64, total: u64) -> u64 {
    let total = total.max(1);
    let finished = finished.min(total);
    if finished == total {
        100
    } else {
        finished.saturating_mul(100) / total
    }
}

fn grouped_progress() -> Arc<MultiProgress> {
    Arc::new(MultiProgress::with_draw_target(
        ProgressDrawTarget::stderr_with_hz(20),
    ))
}

/// Owns the renderer thread while common crates emit progress through a channel.
pub struct ProgressSession {
    sender: Option<ProgressSender>,
    worker: Option<JoinHandle<()>>,
}

impl ProgressSession {
    fn spawn(routes: Vec<ProgressRoute>) -> Self {
        let (sender, receiver) = ProgressSender::channel();
        let worker = std::thread::spawn(move || render_updates(receiver, routes));
        Self {
            sender: Some(sender),
            worker: Some(worker),
        }
    }

    pub fn sender(&self) -> ProgressSender {
        self.sender
            .as_ref()
            .expect("progress session already finished")
            .clone()
    }

    pub fn finish(mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for ProgressSession {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct ProgressRoute {
    lane: ProgressLane,
    unit: ProgressUnit,
    bar: StepProgress,
}

fn render_updates(receiver: ProgressReceiver, routes: Vec<ProgressRoute>) {
    let mut last_observation = std::collections::HashMap::<ProgressLane, std::time::Instant>::new();
    let mut buffered = std::collections::HashMap::<ProgressLane, ProgressUpdate>::new();
    while let Some(update) = receiver.recv() {
        let lane = match &update {
            ProgressUpdate::Started { lane, .. }
            | ProgressUpdate::Advanced { lane, .. }
            | ProgressUpdate::Finished { lane }
            | ProgressUpdate::Failed { lane, .. } => *lane,
        };
        if crate::launcher_events::enabled() {
            let may_emit = !matches!(&update, ProgressUpdate::Advanced { .. })
                || last_observation
                    .get(&lane)
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(100));
            if may_emit {
                if let Some(previous) = buffered.remove(&lane) {
                    // Preserve the last observed position at terminal events; never infer completion.
                    crate::launcher_events::emit(griffr_core::LauncherEvent::Progress {
                        update: previous,
                    });
                }
                crate::launcher_events::emit(griffr_core::LauncherEvent::Progress {
                    update: update.clone(),
                });
                last_observation.insert(lane, std::time::Instant::now());
            } else {
                buffered.insert(lane, update.clone());
            }
        }
        let Some(route) = routes.iter().find(|route| route.lane == lane) else {
            continue;
        };
        apply_update(route, update);
    }
    // A producer can close without a terminal lane event; preserve the last real sample.
    for update in buffered.into_values() {
        crate::launcher_events::emit(griffr_core::LauncherEvent::Progress { update });
    }
}

fn apply_update(route: &ProgressRoute, update: ProgressUpdate) {
    match update {
        ProgressUpdate::Started { unit, total, .. } if unit == route.unit => {
            if let Some(total) = total {
                match unit {
                    ProgressUnit::Items => route.bar.update_count(0, total as usize, ""),
                    ProgressUnit::Bytes => route.bar.update_bytes(0, total, ""),
                }
            }
        }
        ProgressUpdate::Advanced {
            finished,
            total,
            item,
            ..
        } => {
            let item = item.as_deref().unwrap_or("");
            match route.unit {
                ProgressUnit::Items => {
                    if let Some(total) = total {
                        route
                            .bar
                            .update_count(finished as usize, total as usize, item);
                    }
                }
                ProgressUnit::Bytes => {
                    if let Some(total) = total {
                        route.bar.update_bytes(finished, total, item);
                    }
                }
            }
        }
        ProgressUpdate::Finished { .. } => route.bar.finish(),
        ProgressUpdate::Failed { reason, .. } => route.bar.finish_with_status(Some(&reason)),
        ProgressUpdate::Started { .. } => {}
    }
}

/// Keeps count-based and byte-based progress on separate terminal rows.
pub struct CountAndByteProgress {
    count: StepProgress,
    bytes: StepProgress,
}

impl CountAndByteProgress {
    pub fn new(
        count_label: impl Into<String>,
        byte_label: impl Into<String>,
        verbose: bool,
    ) -> Self {
        let multi = grouped_progress();
        Self {
            count: StepProgress::new_in(multi.clone(), 0, count_label, verbose),
            bytes: StepProgress::new_in(multi, 1, byte_label, verbose),
        }
    }

    pub fn start(&self, count_lane: ProgressLane, byte_lane: ProgressLane) -> ProgressSession {
        ProgressSession::spawn(vec![
            ProgressRoute {
                lane: count_lane,
                unit: ProgressUnit::Items,
                bar: self.count.clone(),
            },
            ProgressRoute {
                lane: byte_lane,
                unit: ProgressUnit::Bytes,
                bar: self.bytes.clone(),
            },
        ])
    }

    pub fn finish(&self) {
        self.count.finish();
        self.bytes.finish();
    }
}

/// Keeps archive verification, network transfer, extraction, and follow-up work on stable rows.
pub struct ArchiveProgress {
    part_count: StepProgress,
    download: StepProgress,
    extract: StepProgress,
    commit: StepProgress,
    patch: StepProgress,
    delete: StepProgress,
}

impl ArchiveProgress {
    pub fn new(label: &str, verbose: bool) -> Self {
        let multi = grouped_progress();
        Self {
            part_count: StepProgress::new_in(
                multi.clone(),
                0,
                format!("{label}.archive-verify"),
                verbose,
            ),
            download: StepProgress::new_in(
                multi.clone(),
                1,
                format!("{label}.archive-download"),
                verbose,
            ),
            extract: StepProgress::new_in(
                multi.clone(),
                2,
                format!("{label}.archive-extract"),
                verbose,
            ),
            commit: StepProgress::new_in(
                multi.clone(),
                3,
                format!("{label}.archive-commit"),
                verbose,
            ),
            patch: StepProgress::new_in(
                multi.clone(),
                4,
                format!("{label}.archive-patch"),
                verbose,
            ),
            delete: StepProgress::new_in(multi, 5, format!("{label}.archive-delete"), verbose),
        }
    }

    pub fn start(
        &self,
        verify_lane: ProgressLane,
        download_lane: ProgressLane,
        extract_lane: ProgressLane,
        commit_lane: ProgressLane,
        patch_lane: ProgressLane,
        delete_lane: ProgressLane,
    ) -> ProgressSession {
        ProgressSession::spawn(vec![
            ProgressRoute {
                lane: verify_lane,
                unit: ProgressUnit::Items,
                bar: self.part_count.clone(),
            },
            ProgressRoute {
                lane: download_lane,
                unit: ProgressUnit::Bytes,
                bar: self.download.clone(),
            },
            ProgressRoute {
                lane: extract_lane,
                unit: ProgressUnit::Bytes,
                bar: self.extract.clone(),
            },
            ProgressRoute {
                lane: commit_lane,
                unit: ProgressUnit::Items,
                bar: self.commit.clone(),
            },
            ProgressRoute {
                lane: patch_lane,
                unit: ProgressUnit::Items,
                bar: self.patch.clone(),
            },
            ProgressRoute {
                lane: delete_lane,
                unit: ProgressUnit::Items,
                bar: self.delete.clone(),
            },
        ])
    }

    pub fn finish(&self) {
        self.part_count.finish();
        self.download.finish();
        self.extract.finish();
        self.commit.finish();
        self.patch.finish();
        self.delete.finish();
    }
}

#[cfg(test)]
mod tests;

/// Renders progress lanes emitted by a griffr_runtime operation into CLI bars.
pub struct LaneProgress {
    sender: Option<ProgressSender>,
    worker: Option<JoinHandle<()>>,
}

impl LaneProgress {
    pub fn count_and_byte(count_label: &str, byte_label: &str, verbose: bool) -> Self {
        Self::spawn(vec![
            ProgressRoute {
                lane: ProgressLane::INTEGRITY_VERIFY,
                unit: ProgressUnit::Items,
                bar: StepProgress::new(count_label, verbose),
            },
            ProgressRoute {
                lane: ProgressLane::INTEGRITY_DOWNLOAD,
                unit: ProgressUnit::Bytes,
                bar: StepProgress::new(byte_label, verbose),
            },
            ProgressRoute {
                lane: ProgressLane::ARCHIVE_VERIFY,
                unit: ProgressUnit::Items,
                bar: StepProgress::new(format!("{count_label}.archive-verify"), verbose),
            },
            ProgressRoute {
                lane: ProgressLane::ARCHIVE_DOWNLOAD,
                unit: ProgressUnit::Bytes,
                bar: StepProgress::new(format!("{byte_label}.archive-download"), verbose),
            },
            ProgressRoute {
                lane: ProgressLane::ARCHIVE_EXTRACT,
                unit: ProgressUnit::Bytes,
                bar: StepProgress::new(format!("{byte_label}.archive-extract"), verbose),
            },
            ProgressRoute {
                lane: ProgressLane::ARCHIVE_COMMIT,
                unit: ProgressUnit::Items,
                bar: StepProgress::new(format!("{count_label}.archive-commit"), verbose),
            },
            ProgressRoute {
                lane: ProgressLane::ARCHIVE_PATCH,
                unit: ProgressUnit::Items,
                bar: StepProgress::new(format!("{count_label}.archive-patch"), verbose),
            },
            ProgressRoute {
                lane: ProgressLane::ARCHIVE_DELETE,
                unit: ProgressUnit::Items,
                bar: StepProgress::new(format!("{count_label}.archive-delete"), verbose),
            },
            ProgressRoute {
                lane: ProgressLane::FILE_ENSURE_VERIFY,
                unit: ProgressUnit::Items,
                bar: StepProgress::new(format!("{count_label}.ensure"), verbose),
            },
            ProgressRoute {
                lane: ProgressLane::FILE_ENSURE_DOWNLOAD,
                unit: ProgressUnit::Bytes,
                bar: StepProgress::new(format!("{byte_label}.ensure"), verbose),
            },
        ])
    }

    fn spawn(routes: Vec<ProgressRoute>) -> Self {
        let (sender, receiver) = ProgressSender::channel();
        let worker = std::thread::spawn(move || render_lane_routes(receiver, routes));
        Self {
            sender: Some(sender),
            worker: Some(worker),
        }
    }

    pub fn sender(&self) -> ProgressSender {
        self.sender
            .as_ref()
            .expect("lane progress already finished")
            .clone()
    }

    pub fn finish(mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn render_lane_routes(receiver: ProgressReceiver, routes: Vec<ProgressRoute>) {
    while let Some(update) = receiver.recv() {
        let lane = match &update {
            ProgressUpdate::Started { lane, .. }
            | ProgressUpdate::Advanced { lane, .. }
            | ProgressUpdate::Finished { lane }
            | ProgressUpdate::Failed { lane, .. } => *lane,
        };
        crate::launcher_events::emit(griffr_core::LauncherEvent::Progress {
            update: update.clone(),
        });
        for route in routes.iter().filter(|route| route.lane == lane) {
            apply_update(route, update.clone());
        }
    }
}
