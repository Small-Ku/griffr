use super::*;
use crate::task_pool::{TaskPoolConfig, TaskPoolRunner};
use griffr_core::{ChannelPair, GameId};
use griffr_hypergryph_api::client::ApiClient;
use griffr_hypergryph_api::types::{GetLatestGameResponse, PackFile, PackageInfo, PatchInfo};
use md5::Digest;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tempfile::tempdir;

use crate::commands::OperationContext as GlobalOptions;
use zip::write::FileOptions;

fn test_global_options() -> GlobalOptions {
    GlobalOptions {
        resource_policy: crate::commands::ResourcePolicy::PackageOnly,
        ..GlobalOptions::default()
    }
}
mod archives;
mod live_api;
mod package_selection;

#[test]
fn global_options_apply_explicit_task_pool_volume_policy() {
    let mut opts = test_global_options();
    opts.task_pool.default_volume_policy = crate::task_pool::VolumeIoPolicy::new(
        3,
        1,
        2,
        4,
        crate::task_pool::VolumeStreamingMode::Exclusive,
    );
    opts.task_pool.reuse_queue_limit = 24;

    let config = opts.task_pool_config();
    assert_eq!(
        config.default_volume_policy,
        crate::task_pool::VolumeIoPolicy::new(
            3,
            1,
            2,
            4,
            crate::task_pool::VolumeStreamingMode::Exclusive,
        )
    );
    assert_eq!(config.reuse_queue_limit, 24);
}
