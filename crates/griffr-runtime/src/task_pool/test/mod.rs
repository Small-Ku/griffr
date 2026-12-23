use super::*;
use crate::task_pool::fs_ops::{make_partial_download_path, make_temp_write_path, write_file};
use md5::{Digest, Md5};
use std::io::Write;
use std::path::PathBuf;
use tempfile::tempdir;
use zip::write::FileOptions;

mod archive;
mod download;

fn direct_install_marker(root: &std::path::Path) {
    let state = crate::InstallChangeState::new(
        crate::InstallChangeKind::Update,
        crate::InstallChangeSource::Manifest,
        griffr_core::GameTarget::hypergryph(
            griffr_core::GameId::ENDFIELD,
            griffr_core::RegionId::Cn,
            griffr_core::ChannelPair::parse(griffr_core::RegionId::Cn, None, None).unwrap(),
        )
        .unwrap(),
        Some("1.0".into()),
        "1.1",
        None,
        Vec::new(),
        false,
    );
    crate::start_install_change(root, &state).unwrap();
}
