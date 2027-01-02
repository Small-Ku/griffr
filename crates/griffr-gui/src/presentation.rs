//! Presentation-only projection of ordered progress observations.
use griffr_core::{ProgressLane, ProgressUnit, ProgressUpdate};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneView {
    pub lane: ProgressLane,
    pub unit: Option<ProgressUnit>,
    pub finished: u64,
    pub total: Option<u64>,
    pub status: LaneStatus,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaneStatus {
    Active,
    Complete,
    Failed(String),
}
pub fn apply_progress(lanes: &mut Vec<LaneView>, event: ProgressUpdate) {
    let lane = match &event {
        ProgressUpdate::Started { lane, .. }
        | ProgressUpdate::Advanced { lane, .. }
        | ProgressUpdate::Finished { lane }
        | ProgressUpdate::Failed { lane, .. } => *lane,
    };
    let index = lanes
        .iter()
        .position(|x| x.lane == lane)
        .unwrap_or_else(|| {
            lanes.push(LaneView {
                lane,
                unit: None,
                finished: 0,
                total: None,
                status: LaneStatus::Active,
            });
            lanes.len() - 1
        });
    let state = &mut lanes[index];
    match event {
        ProgressUpdate::Started { unit, total, .. } => {
            let finished = if state.unit == Some(unit) {
                state.finished
            } else {
                0
            };
            *state = LaneView {
                lane,
                unit: Some(unit),
                finished,
                total,
                status: LaneStatus::Active,
            };
        }
        ProgressUpdate::Advanced {
            finished, total, ..
        } => {
            // Progress is an observed fact. No percentage guessed for unknown totals.
            state.finished = state.finished.max(finished);
            if total.is_some() {
                state.total = total;
            }
        }
        ProgressUpdate::Finished { .. } => state.status = LaneStatus::Complete,
        ProgressUpdate::Failed { reason, .. } => state.status = LaneStatus::Failed(reason),
    }
}
pub fn byte_label(value: u64) -> String {
    if value >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", value as f64 / 1073741824.)
    } else if value >= 1024 * 1024 {
        format!("{:.1} MiB", value as f64 / 1048576.)
    } else if value >= 1024 {
        format!("{:.1} KiB", value as f64 / 1024.)
    } else {
        format!("{value} B")
    }
}
impl LaneView {
    pub fn label(&self, locale: griffr_runtime::MediaLocale) -> String {
        let format = |value| {
            if self.unit == Some(ProgressUnit::Bytes) {
                byte_label(value)
            } else {
                value.to_string()
            }
        };
        match self.total {
            Some(total) => format!("{} / {}", format(self.finished), format(total)),
            None => format!(
                "{} · {}",
                format(self.finished),
                crate::i18n::Text::UnknownTotal.get(locale)
            ),
        }
    }
    pub fn percent(&self) -> Option<f32> {
        self.total
            .filter(|total| *total > 0)
            .map(|total| ((self.finished.min(total) as f64 / total as f64) * 100.) as f32)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separate_lanes_and_failures_are_not_completion() {
        let mut lanes = Vec::new();
        let a = ProgressLane::ARCHIVE_DOWNLOAD;
        let b = ProgressLane::INTEGRITY_VERIFY;
        apply_progress(
            &mut lanes,
            ProgressUpdate::Started {
                lane: a,
                unit: ProgressUnit::Bytes,
                total: Some(100),
            },
        );
        apply_progress(
            &mut lanes,
            ProgressUpdate::Started {
                lane: b,
                unit: ProgressUnit::Items,
                total: None,
            },
        );
        apply_progress(
            &mut lanes,
            ProgressUpdate::Advanced {
                lane: a,
                finished: 50,
                total: Some(100),
                item: None,
            },
        );
        apply_progress(
            &mut lanes,
            ProgressUpdate::Advanced {
                lane: a,
                finished: 10,
                total: Some(100),
                item: None,
            },
        );
        apply_progress(
            &mut lanes,
            ProgressUpdate::Failed {
                lane: a,
                item: None,
                reason: "failure".into(),
            },
        );
        assert_eq!(lanes[0].percent(), Some(50.));
        assert!(matches!(lanes[0].status, LaneStatus::Failed(_)));
        assert_eq!(lanes[1].percent(), None);
    }
}
