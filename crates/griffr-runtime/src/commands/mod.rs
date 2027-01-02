//! Frontend-neutral command execution shared by CLI and GUI.
//!
//! Operations use `TaskPoolRunner` with canonical `ProgressSender` lanes and a
//! non-blocking `EventSender` for structured `LauncherEvent`s. No terminal or
//! GUI toolkit dependencies live here.

pub mod archive_graph;
pub(crate) mod batch;
mod install;
pub mod predownload;

pub use install::{install_game, InstallOptions};

pub(crate) mod update;
pub(crate) mod verify;
pub mod yostar;

use griffr_core::LauncherEvent;
use griffr_hypergryph_api::{ApiTargetOverrides, InstallTargetOverrides};

use crate::task_pool::{TaskPoolConfig, TaskPoolRunnerGroup};
use crate::ProgressSender;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourcePolicy {
    Auto,
    PackageOnly,
}
impl ResourcePolicy {
    pub const fn uses_resource_index(self) -> bool {
        matches!(self, Self::Auto)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyScope {
    All,
    Core,
    Resources,
}

#[derive(Debug)]
pub enum CommandEvent {
    Launcher(LauncherEvent),
    Phase(String),
    Info(String),
    Warning(String),
    Success(String),
    DryRun(String),
    PatchCheck(Box<crate::PatchCheckReport>),
    Report(serde_json::Value),
}

#[derive(Debug, Clone, Copy)]
pub struct BatchOptions {
    pub jobs: usize,
    pub fail_fast: bool,
    pub keep_going: bool,
}
impl Default for BatchOptions {
    fn default() -> Self {
        Self {
            jobs: 1,
            keep_going: false,
            fail_fast: false,
        }
    }
}
impl BatchOptions {
    pub(crate) const fn continue_after_failure(self) -> bool {
        self.keep_going || !self.fail_fast
    }
}

#[derive(Debug, Clone, Default)]
pub struct InstallTargetOverrideArgs {
    pub api: ApiTargetOverrides,
    pub exe_name: Option<String>,
    pub data_root: Option<String>,
}
impl From<InstallTargetOverrideArgs> for InstallTargetOverrides {
    fn from(args: InstallTargetOverrideArgs) -> Self {
        Self {
            api: args.api,
            exe_name: args.exe_name,
            data_root: args.data_root,
        }
    }
}

/// Structured event sender for non-lane events (`UpdatePlan`, `Verification`).
#[derive(Clone, Default)]
pub struct EventSender {
    tx: Option<flume::Sender<CommandEvent>>,
}
pub struct EventReceiver {
    rx: flume::Receiver<CommandEvent>,
}
impl EventSender {
    pub fn disabled() -> Self {
        Self::default()
    }
    pub fn channel() -> (Self, EventReceiver) {
        let (tx, rx) = flume::unbounded();
        (Self { tx: Some(tx) }, EventReceiver { rx })
    }
    fn emit(&self, event: LauncherEvent) {
        self.send(CommandEvent::Launcher(event));
    }
    fn patch_check(&self, report: &crate::PatchCheckReport) {
        self.send(CommandEvent::PatchCheck(Box::new(report.clone())));
    }
    fn phase(&self, msg: impl Into<String>) {
        self.send(CommandEvent::Phase(msg.into()));
    }
    fn info(&self, msg: impl Into<String>) {
        self.send(CommandEvent::Info(msg.into()));
    }
    fn warning(&self, msg: impl Into<String>) {
        self.send(CommandEvent::Warning(msg.into()));
    }
    fn success(&self, msg: impl Into<String>) {
        self.send(CommandEvent::Success(msg.into()));
    }
    fn send(&self, event: CommandEvent) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(event);
        }
    }
}
impl EventReceiver {
    pub fn try_recv(&self) -> Option<CommandEvent> {
        self.rx.try_recv().ok()
    }
    pub fn recv(&self) -> Option<CommandEvent> {
        self.rx.recv().ok()
    }
}

/// Options for shared install/update/verify/predownload operations.
#[derive(Clone)]
pub struct OperationContext {
    pub dry_run: bool,
    pub verbose: bool,
    pub skip_verify: bool,
    pub force_full_package: bool,
    pub resource_policy: ResourcePolicy,
    pub keep_pack_archives: bool,
    pub task_pool: TaskPoolConfig,
    pub progress: ProgressSender,
    pub events: EventSender,
    pub structured_report: bool,
}
impl std::fmt::Debug for OperationContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperationContext")
            .field("dry_run", &self.dry_run)
            .field("verbose", &self.verbose)
            .field("skip_verify", &self.skip_verify)
            .field("force_full_package", &self.force_full_package)
            .field("resource_policy", &self.resource_policy)
            .field("keep_pack_archives", &self.keep_pack_archives)
            .field("structured_report", &self.structured_report)
            .finish()
    }
}
impl Default for OperationContext {
    fn default() -> Self {
        Self {
            dry_run: false,
            verbose: false,
            skip_verify: false,
            force_full_package: false,
            resource_policy: ResourcePolicy::Auto,
            keep_pack_archives: false,
            task_pool: TaskPoolConfig::default(),
            progress: ProgressSender::disabled(),
            events: EventSender::disabled(),
            structured_report: false,
        }
    }
}
impl OperationContext {
    pub fn task_pool_config(&self) -> TaskPoolConfig {
        self.task_pool.clone()
    }
    pub fn task_pool_batch(
        &self,
        _target_jobs: usize,
    ) -> crate::error::Result<(TaskPoolRunnerGroup, TaskPoolConfig)> {
        let config = self.task_pool_config();
        let group = TaskPoolRunnerGroup::new(config.clone())?;
        Ok((group, config))
    }
    pub fn batch_parallelism_limit(&self) -> usize {
        let config = self.task_pool_config();
        config
            .network_slots
            .min(config.cpu_slots)
            .min(config.blocking_slots)
            .max(1)
    }
    pub fn is_dry_run(&self) -> bool {
        self.dry_run
    }
    pub fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }
    pub fn verbose(&self, message: impl AsRef<str>) {
        if self.verbose {
            tracing::debug!("{}", message.as_ref());
        }
    }
    pub fn dry_run(&self, message: impl AsRef<str>) {
        if self.dry_run {
            self.events
                .send(CommandEvent::DryRun(message.as_ref().to_owned()));
        }
    }
}

pub use predownload::{
    check as predownload_check, fetch as predownload_fetch, resume as predownload_resume,
};
pub use update::update as update_installations;
pub use verify::verify as verify_installations;

pub(crate) type VerifyScopeArg = VerifyScope;
pub(crate) type BatchArgs = BatchOptions;

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GiB", b / GB)
    } else if b >= MB {
        format!("{:.2} MiB", b / MB)
    } else if b >= KB {
        format!("{:.2} KiB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
