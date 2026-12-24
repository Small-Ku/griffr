//! Optional machine-readable sidecar. CLI remains authoritative; loss of an observer cannot fail work.
use griffr_core::{LauncherEvent, LauncherEventRecord};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::Path,
    sync::{Mutex, OnceLock},
};

static SINK: OnceLock<Mutex<File>> = OnceLock::new();

pub(crate) fn init(path: &Path) -> anyhow::Result<()> {
    // Never overwrite an existing file or follow an existing symlink.
    let file = OpenOptions::new().write(true).create_new(true).open(path)?;
    SINK.set(Mutex::new(file))
        .map_err(|_| anyhow::anyhow!("launcher event sink already initialized"))?;
    Ok(())
}
pub(crate) fn enabled() -> bool {
    SINK.get().is_some()
}

pub(crate) fn emit(event: LauncherEvent) {
    let Some(sink) = SINK.get() else {
        return;
    };
    let Ok(mut sink) = sink.lock() else {
        return;
    };
    let _ = write_record(&mut *sink, event);
}
fn write_record(out: &mut impl Write, event: LauncherEvent) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(&LauncherEventRecord::new(event))?;
    bytes.push(b'\n');
    out.write_all(&bytes)?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use griffr_core::{ProgressLane, ProgressUnit, ProgressUpdate};
    #[test]
    fn progress_roundtrip_and_independent_lanes() {
        let mut bytes = Vec::new();
        let updates = [
            ProgressUpdate::Started {
                lane: ProgressLane::ARCHIVE_DOWNLOAD,
                unit: ProgressUnit::Bytes,
                total: Some(100),
            },
            ProgressUpdate::Started {
                lane: ProgressLane::INTEGRITY_VERIFY,
                unit: ProgressUnit::Items,
                total: None,
            },
            ProgressUpdate::Failed {
                lane: ProgressLane::ARCHIVE_DOWNLOAD,
                item: None,
                reason: "test".into(),
            },
        ];
        for update in &updates {
            write_record(
                &mut bytes,
                LauncherEvent::Progress {
                    update: update.clone(),
                },
            )
            .unwrap();
        }
        let lines: Vec<_> = String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<LauncherEventRecord>(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        for (line, update) in lines.into_iter().zip(updates) {
            assert_eq!(
                line,
                LauncherEventRecord::new(LauncherEvent::Progress { update })
            );
        }
    }
}
