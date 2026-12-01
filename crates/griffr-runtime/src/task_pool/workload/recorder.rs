use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use super::{
    TraceFooter, WorkloadCaptureMode, WorkloadRecord, WorkloadRecordPayload, WorkloadTrace,
    WorkloadTraceHeader,
};
use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordDisposition {
    Stored,
    Dropped,
    Disabled,
}

#[derive(Debug)]
pub struct TraceSink {
    inner: TraceSinkInner,
    next_sequence: u64,
    event_count: u64,
    node_count: u64,
    edge_count: u64,
    dropped_event_count: Arc<AtomicU64>,
    peak_queued_events: Arc<AtomicUsize>,
}

#[derive(Debug)]
enum TraceSinkInner {
    Disabled,
    Memory(Vec<WorkloadRecord>),
    Streaming(StreamingSink),
}

#[derive(Debug)]
struct StreamingSink {
    mode: WorkloadCaptureMode,
    tx: flume::Sender<WriterMessage>,
    worker: Option<JoinHandle<WriterOutcome>>,
}

// Keep the record inline: boxing every hot-path event would add one heap allocation per
// trace record solely to shrink this channel enum. The bounded queue already caps memory.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
enum WriterMessage {
    Record(WorkloadRecord),
    Finish(TraceFooter),
}

#[derive(Debug, Default)]
struct WriterOutcome {
    writer_error: Option<String>,
    footer_written: bool,
}

#[derive(Debug)]
pub struct TraceSinkFinish {
    pub trace: Option<WorkloadTrace>,
    pub footer: TraceFooter,
    pub footer_written: bool,
}

impl TraceSink {
    pub fn disabled() -> Self {
        Self {
            inner: TraceSinkInner::Disabled,
            next_sequence: 0,
            event_count: 0,
            node_count: 0,
            edge_count: 0,
            dropped_event_count: Arc::new(AtomicU64::new(0)),
            peak_queued_events: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn memory(header: WorkloadTraceHeader) -> Result<Self> {
        let mut sink = Self {
            inner: TraceSinkInner::Memory(Vec::new()),
            next_sequence: 0,
            event_count: 0,
            node_count: 0,
            edge_count: 0,
            dropped_event_count: Arc::new(AtomicU64::new(0)),
            peak_queued_events: Arc::new(AtomicUsize::new(0)),
        };
        sink.store_required(WorkloadRecordPayload::Header(header))?;
        Ok(sink)
    }

    pub fn streaming(
        path: impl AsRef<Path>,
        header: WorkloadTraceHeader,
        channel_capacity: usize,
    ) -> Result<Self> {
        if !matches!(
            header.capture_mode,
            WorkloadCaptureMode::StreamingStrict | WorkloadCaptureMode::StreamingLossAware
        ) {
            return Err(Error::Message {
                context: "Workload trace configuration error: ",
                detail: "streaming sink requires a streaming capture mode".to_owned(),
            });
        }
        let path = path.as_ref();
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = File::create(path)?;
        let (tx, rx) = flume::bounded(channel_capacity.max(1));
        let worker = thread::Builder::new()
            .name("griffr-workload-trace-writer".to_owned())
            .spawn(move || writer_main(file, rx))
            .map_err(Error::Io)?;
        let mode = header.capture_mode;
        let mut sink = Self {
            inner: TraceSinkInner::Streaming(StreamingSink {
                mode,
                tx,
                worker: Some(worker),
            }),
            next_sequence: 0,
            event_count: 0,
            node_count: 0,
            edge_count: 0,
            dropped_event_count: Arc::new(AtomicU64::new(0)),
            peak_queued_events: Arc::new(AtomicUsize::new(0)),
        };
        sink.store_required(WorkloadRecordPayload::Header(header))?;
        Ok(sink)
    }

    #[inline]
    pub fn enabled(&self) -> bool {
        !matches!(self.inner, TraceSinkInner::Disabled)
    }

    pub fn record(&mut self, payload: WorkloadRecordPayload) -> Result<RecordDisposition> {
        match self.inner {
            TraceSinkInner::Disabled => Ok(RecordDisposition::Disabled),
            TraceSinkInner::Memory(_) => self.store_required(payload),
            TraceSinkInner::Streaming(StreamingSink {
                mode: WorkloadCaptureMode::StreamingStrict,
                ..
            }) => self.store_required(payload),
            TraceSinkInner::Streaming(StreamingSink {
                mode: WorkloadCaptureMode::StreamingLossAware,
                ..
            }) => self.try_store(payload),
            TraceSinkInner::Streaming(StreamingSink {
                mode: WorkloadCaptureMode::Memory,
                ..
            }) => unreachable!("streaming constructor rejects memory mode"),
        }
    }

    pub fn dropped_event_count(&self) -> u64 {
        self.dropped_event_count.load(Ordering::Relaxed)
    }

    pub fn peak_queued_events(&self) -> usize {
        self.peak_queued_events.load(Ordering::Relaxed)
    }

    pub fn finish(mut self) -> Result<TraceSinkFinish> {
        if matches!(self.inner, TraceSinkInner::Disabled) {
            let footer = self.build_footer(true, None);
            return Ok(TraceSinkFinish {
                trace: None,
                footer,
                footer_written: false,
            });
        }

        let mut footer = self.build_footer(true, None);
        footer.record_count = self.next_sequence.saturating_add(1);
        let footer_record = WorkloadRecord {
            sequence: self.next_sequence,
            payload: WorkloadRecordPayload::Footer(footer.clone()),
        };

        match &mut self.inner {
            TraceSinkInner::Memory(records) => {
                records.push(footer_record);
                self.next_sequence = self.next_sequence.saturating_add(1);
                let trace = WorkloadTrace {
                    records: std::mem::take(records),
                };
                Ok(TraceSinkFinish {
                    trace: Some(trace),
                    footer,
                    footer_written: true,
                })
            }
            TraceSinkInner::Streaming(streaming) => {
                // Footer is a control record: even loss-aware capture blocks here so the writer
                // gets an explicit shutdown boundary and a durable incompleteness count.
                streaming
                    .tx
                    .send(WriterMessage::Finish(footer.clone()))
                    .map_err(|_| writer_disconnected())?;
                update_peak(&self.peak_queued_events, streaming.tx.len());
                let worker = streaming.worker.take().ok_or_else(|| Error::Message {
                    context: "Workload trace writer error: ",
                    detail: "writer worker already joined".to_owned(),
                })?;
                let outcome = worker.join().map_err(|_| Error::Message {
                    context: "Workload trace writer error: ",
                    detail: "writer worker panicked".to_owned(),
                })?;
                if let Some(writer_error) = outcome.writer_error {
                    footer.capture_complete = false;
                    footer.writer_error = Some(writer_error);
                }
                Ok(TraceSinkFinish {
                    trace: None,
                    footer,
                    footer_written: outcome.footer_written,
                })
            }
            TraceSinkInner::Disabled => unreachable!(),
        }
    }

    fn store_required(&mut self, payload: WorkloadRecordPayload) -> Result<RecordDisposition> {
        let record = WorkloadRecord {
            sequence: self.next_sequence,
            payload,
        };
        match &mut self.inner {
            TraceSinkInner::Disabled => return Ok(RecordDisposition::Disabled),
            TraceSinkInner::Memory(records) => records.push(record),
            TraceSinkInner::Streaming(streaming) => {
                streaming
                    .tx
                    .send(WriterMessage::Record(record))
                    .map_err(|_| writer_disconnected())?;
                update_peak(&self.peak_queued_events, streaming.tx.len());
            }
        }
        self.account_stored_payload();
        self.next_sequence = self.next_sequence.saturating_add(1);
        Ok(RecordDisposition::Stored)
    }

    fn try_store(&mut self, payload: WorkloadRecordPayload) -> Result<RecordDisposition> {
        let record = WorkloadRecord {
            sequence: self.next_sequence,
            payload,
        };
        let TraceSinkInner::Streaming(streaming) = &mut self.inner else {
            return self.store_required(record.payload);
        };
        match streaming.tx.try_send(WriterMessage::Record(record)) {
            Ok(()) => {
                update_peak(&self.peak_queued_events, streaming.tx.len());
                self.account_stored_payload();
                self.next_sequence = self.next_sequence.saturating_add(1);
                Ok(RecordDisposition::Stored)
            }
            Err(flume::TrySendError::Full(_)) => {
                self.dropped_event_count.fetch_add(1, Ordering::Relaxed);
                Ok(RecordDisposition::Dropped)
            }
            Err(flume::TrySendError::Disconnected(_)) => Err(writer_disconnected()),
        }
    }

    fn account_stored_payload(&mut self) {
        // The just-stored payload is at next_sequence. Inspecting the record again would require
        // cloning it; counts are instead incremented by the public typed helpers below.
    }

    pub fn record_node(&mut self, node: super::WorkloadNode) -> Result<RecordDisposition> {
        let result = self.record(WorkloadRecordPayload::Node(node))?;
        if result == RecordDisposition::Stored {
            self.node_count = self.node_count.saturating_add(1);
        }
        Ok(result)
    }

    pub fn record_edge(&mut self, edge: super::WorkloadEdge) -> Result<RecordDisposition> {
        let result = self.record(WorkloadRecordPayload::Edge(edge))?;
        if result == RecordDisposition::Stored {
            self.edge_count = self.edge_count.saturating_add(1);
        }
        Ok(result)
    }

    pub fn record_event(&mut self, event: super::WorkloadEvent) -> Result<RecordDisposition> {
        let result = self.record(WorkloadRecordPayload::Event(event))?;
        if result == RecordDisposition::Stored {
            self.event_count = self.event_count.saturating_add(1);
        }
        Ok(result)
    }

    fn build_footer(&self, capture_complete: bool, writer_error: Option<String>) -> TraceFooter {
        let dropped_event_count = self.dropped_event_count();
        TraceFooter {
            record_count: self.next_sequence,
            event_count: self.event_count,
            node_count: self.node_count,
            edge_count: self.edge_count,
            dropped_event_count,
            peak_queued_events: self.peak_queued_events(),
            capture_complete,
            complete_for_replay: capture_complete && dropped_event_count == 0,
            writer_error,
        }
    }
}

impl Drop for TraceSink {
    fn drop(&mut self) {
        let TraceSinkInner::Streaming(streaming) = &mut self.inner else {
            return;
        };
        if streaming.worker.is_none() {
            return;
        }

        let dropped_event_count = self.dropped_event_count.load(Ordering::Relaxed);
        let footer = TraceFooter {
            record_count: self.next_sequence.saturating_add(1),
            event_count: self.event_count,
            node_count: self.node_count,
            edge_count: self.edge_count,
            dropped_event_count,
            peak_queued_events: self.peak_queued_events.load(Ordering::Relaxed),
            capture_complete: false,
            complete_for_replay: false,
            writer_error: Some("capture_aborted".to_owned()),
        };
        let _ = streaming.tx.send(WriterMessage::Finish(footer));
        if let Some(worker) = streaming.worker.take() {
            let _ = worker.join();
        }
    }
}

fn update_peak(peak: &AtomicUsize, queued: usize) {
    peak.fetch_max(queued, Ordering::Relaxed);
}

fn writer_main(file: File, rx: flume::Receiver<WriterMessage>) -> WriterOutcome {
    let mut writer = BufWriter::new(file);
    let mut outcome = WriterOutcome::default();
    while let Ok(message) = rx.recv() {
        match message {
            WriterMessage::Record(record) => {
                if outcome.writer_error.is_none() {
                    if let Err(error) = write_record(&mut writer, &record) {
                        outcome.writer_error = Some(io_error_code(&error));
                    }
                }
            }
            WriterMessage::Finish(mut footer) => {
                if outcome.writer_error.is_some() {
                    break;
                }
                footer.record_count = footer.record_count.max(1);
                let record = WorkloadRecord {
                    sequence: footer.record_count.saturating_sub(1),
                    payload: WorkloadRecordPayload::Footer(footer),
                };
                match write_record(&mut writer, &record).and_then(|()| writer.flush()) {
                    Ok(()) => outcome.footer_written = true,
                    Err(error) => outcome.writer_error = Some(io_error_code(&error)),
                }
                break;
            }
        }
    }
    outcome
}

fn write_record(writer: &mut BufWriter<File>, record: &WorkloadRecord) -> std::io::Result<()> {
    serde_json::to_writer(&mut *writer, record).map_err(std::io::Error::other)?;
    writer.write_all(b"\n")
}

fn writer_disconnected() -> Error {
    Error::Message {
        context: "Workload trace writer error: ",
        detail: "writer channel disconnected".to_owned(),
    }
}

fn io_error_code(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => format!("io_os_error:{code}"),
        None => format!("io_kind:{:?}", error.kind()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::task_pool::workload::{
        MachineProfile, SchedulerConfigProfile, WorkloadTimeModel, WorkloadVolumePolicy,
        WorkloadVolumeStreamingMode, WORKLOAD_TRACE_SCHEMA_VERSION,
    };

    fn header(mode: WorkloadCaptureMode) -> WorkloadTraceHeader {
        WorkloadTraceHeader {
            schema_version: WORKLOAD_TRACE_SCHEMA_VERSION,
            run_id: 1,
            runner_id: 1,
            time_model: WorkloadTimeModel::MonotonicRelativeNanoseconds,
            wall_clock_start_unix_ns: None,
            source_tree: "tree".to_owned(),
            workload_kind: Some("test".to_owned()),
            capture_mode: mode,
            scheduler: SchedulerConfigProfile {
                cpu_slots: 1,
                hdiff_decoder_slots: 2,
                blocking_slots: 1,
                network_slots: 1,
                extract_slots: 1,
                reuse_queue_limit: 1,
                volume_write_reservation_delay_ns: 15_000_000,
                ready_frontier_limit: 256,
                priority_lookahead: 64,
                continuation_burst: 4,
                default_volume_policy: WorkloadVolumePolicy {
                    read_limit: 1,
                    write_limit: 1,
                    metadata_limit: 1,
                    streaming_pressure_limit: 1,
                    streaming_mode: WorkloadVolumeStreamingMode::Mixed,
                },
                volume_policy_overrides: Vec::new(),
            },
            machine: MachineProfile {
                os: "test".to_owned(),
                architecture: "test".to_owned(),
                available_parallelism: 1,
                md5_verify_batch_capacity: 1,
            },
        }
    }

    fn temp_trace(name: &str) -> std::path::PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "griffr-{name}-{}-{unique}.ndjson",
            std::process::id()
        ))
    }

    #[test]
    fn memory_sink_finishes_with_footer() {
        let sink = TraceSink::memory(header(WorkloadCaptureMode::Memory)).unwrap();
        let finished = sink.finish().unwrap();
        let trace = finished.trace.unwrap();
        assert!(finished.footer_written);
        assert_eq!(trace.records.len(), 2);
        assert_eq!(trace.footer().unwrap().record_count, 2);
        assert!(trace.footer().unwrap().complete_for_replay);
    }

    #[test]
    fn strict_streaming_sink_flushes_footer() {
        let path = temp_trace("strict");
        let sink =
            TraceSink::streaming(&path, header(WorkloadCaptureMode::StreamingStrict), 1).unwrap();
        let finished = sink.finish().unwrap();
        assert!(finished.footer_written);
        let trace = WorkloadTrace::from_path(&path).unwrap();
        assert!(trace.footer().unwrap().complete_for_replay);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn dropped_streaming_sink_writes_incomplete_footer() {
        let path = temp_trace("drop-footer");
        {
            let mut sink =
                TraceSink::streaming(&path, header(WorkloadCaptureMode::StreamingStrict), 4)
                    .unwrap();
            sink.record(WorkloadRecordPayload::Volume(
                super::super::SanitizedVolume {
                    volume_id: "volume#01".to_owned(),
                },
            ))
            .unwrap();
        }

        let trace = WorkloadTrace::from_path(&path).unwrap();
        let footer = trace.footer().expect("drop must emit footer");
        assert!(!footer.capture_complete);
        assert!(!footer.complete_for_replay);
        assert_eq!(footer.writer_error.as_deref(), Some("capture_aborted"));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn synthetic_recorder_performance_guard_reports_metrics() {
        use std::time::Instant;

        use super::super::{WorkloadEvent, WorkloadEventKind, WorkloadNodeId};

        const EVENTS: u64 = 20_000;
        fn event(sequence: u64) -> WorkloadEvent {
            WorkloadEvent {
                event_sequence: sequence,
                elapsed_ns: sequence,
                kind: WorkloadEventKind::Created {
                    node: WorkloadNodeId {
                        run_id: 1,
                        node_id: 0,
                    },
                },
            }
        }

        let started = Instant::now();
        let mut disabled = TraceSink::disabled();
        for sequence in 0..EVENTS {
            disabled.record_event(event(sequence)).unwrap();
        }
        let disabled_ns = started.elapsed().as_nanos() / u128::from(EVENTS);

        let started = Instant::now();
        let mut memory = TraceSink::memory(header(WorkloadCaptureMode::Memory)).unwrap();
        for sequence in 0..EVENTS {
            memory.record_event(event(sequence)).unwrap();
        }
        let memory_finished = memory.finish().unwrap();
        let memory_ns = started.elapsed().as_nanos() / u128::from(EVENTS);
        let mut memory_bytes = Vec::new();
        memory_finished
            .trace
            .as_ref()
            .unwrap()
            .write_ndjson(&mut memory_bytes)
            .unwrap();

        let path = temp_trace("perf-guard");
        let started = Instant::now();
        let mut streaming =
            TraceSink::streaming(&path, header(WorkloadCaptureMode::StreamingStrict), 4096)
                .unwrap();
        for sequence in 0..EVENTS {
            streaming.record_event(event(sequence)).unwrap();
        }
        let streaming_finished = streaming.finish().unwrap();
        let streaming_ns = started.elapsed().as_nanos() / u128::from(EVENTS);
        let streaming_bytes = std::fs::metadata(&path).unwrap().len();
        std::fs::remove_file(path).unwrap();

        let memory_bytes_per_event = memory_bytes.len() as f64 / EVENTS as f64;
        let streaming_bytes_per_event = streaming_bytes as f64 / EVENTS as f64;
        eprintln!(
            "M5_RECORDER_PERF disabled_ns_per_event={disabled_ns} memory_ns_per_event={memory_ns} streaming_ns_per_event={streaming_ns} memory_events_per_sec={:.0} streaming_events_per_sec={:.0} peak_queued_events={} memory_bytes_per_event={memory_bytes_per_event:.2} streaming_bytes_per_event={streaming_bytes_per_event:.2}",
            1_000_000_000_f64 / memory_ns.max(1) as f64,
            1_000_000_000_f64 / streaming_ns.max(1) as f64,
            streaming_finished.footer.peak_queued_events,
        );
        assert_eq!(memory_finished.footer.event_count, EVENTS);
        assert_eq!(streaming_finished.footer.event_count, EVENTS);
        assert!(streaming_finished.footer.complete_for_replay);
    }

    #[test]
    fn loss_aware_mode_marks_drops_and_never_claims_replay_authority() {
        let path = temp_trace("loss-aware");
        let mut sink =
            TraceSink::streaming(&path, header(WorkloadCaptureMode::StreamingLossAware), 1)
                .unwrap();

        // The writer can drain concurrently, so produce enough records to force a bounded-channel
        // full condition without relying on exact scheduling.
        let payload = super::super::SanitizedVolume {
            volume_id: "volume#01".to_owned(),
        };
        for _ in 0..100_000 {
            let _ = sink
                .record(WorkloadRecordPayload::Volume(payload.clone()))
                .unwrap();
            if sink.dropped_event_count() > 0 {
                break;
            }
        }
        assert!(sink.dropped_event_count() > 0);
        assert!(sink.peak_queued_events() <= 1);
        let finished = sink.finish().unwrap();
        assert!(!finished.footer.complete_for_replay);
        assert!(finished.footer.dropped_event_count > 0);
        let trace = WorkloadTrace::from_path(&path).unwrap();
        assert!(!trace.footer().unwrap().complete_for_replay);
        std::fs::remove_file(path).unwrap();
    }
}
