use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use futures_util::{stream, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::{
    griffr_path, normalize_logical_path, remove_empty_dirs_recursive, ArtifactExpectation,
    ArtifactSource,
};

use super::{commit_vfs_manifests, ResourceIdentity, VfsTaskPlan};

const RESOURCE_BASELINE_STATE_NAME: &str = "resource-baseline.json";
const RESOURCE_BASELINE_PENDING_NAME: &str = "resource-baseline.pending.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedResourceFile {
    pub path: String,
    pub md5: String,
    pub size: u64,
}

impl ManagedResourceFile {
    pub(super) fn expectation(&self) -> ArtifactExpectation {
        ArtifactExpectation::new(&self.path, &self.md5, Some(self.size))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ResourceBaselineState {
    identity: ResourceIdentity,
    files: Vec<ManagedResourceFile>,
}

fn resource_baseline_state(
    identity: ResourceIdentity,
    files: &[ManagedResourceFile],
) -> ResourceBaselineState {
    ResourceBaselineState {
        identity,
        files: files.to_vec(),
    }
}

fn state_path(install_root: &Path) -> PathBuf {
    griffr_path(install_root).join(RESOURCE_BASELINE_STATE_NAME)
}

fn pending_path(install_root: &Path) -> PathBuf {
    griffr_path(install_root).join(RESOURCE_BASELINE_PENDING_NAME)
}

async fn read_state(path: &Path) -> Result<Option<ResourceBaselineState>> {
    let bytes = match compio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(Error::IoAt {
                action: "open file",
                path: path.to_path_buf(),
                source,
            });
        }
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| Error::Message {
            context: "VFS state error: ",
            detail: format!("Failed to parse {}: {source}", path.display()),
        })
}

/// Read the committed resource claims for delivery cost estimation.
/// These claims describe the old baseline, not proof of current file bytes.
pub async fn read_resource_baseline_files(install_root: &Path) -> Result<Vec<ManagedResourceFile>> {
    Ok(read_state(&state_path(install_root))
        .await?
        .map(|state| state.files)
        .unwrap_or_default())
}

fn write_state(path: &Path, state: &ResourceBaselineState) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(state).map_err(|source| Error::Message {
        context: "VFS state error: ",
        detail: format!("Failed to serialize resource baseline state: {source}"),
    })?;
    crate::task_pool::fs_ops::write_atomic_bytes(path, &bytes)
}

async fn remove_pending(path: &Path) -> Result<()> {
    match compio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::IoAt {
            action: "remove file or directory",
            path: path.to_path_buf(),
            source,
        }),
    }
}

async fn prune_previous_files(
    streaming_assets_root: &Path,
    previous: Option<&ResourceBaselineState>,
    current_files: &[ManagedResourceFile],
    protected_paths: BTreeSet<String>,
) -> Result<()> {
    let Some(previous) = previous else {
        return Ok(());
    };
    let current = current_files
        .iter()
        .map(|file| normalize_logical_path(&file.path))
        .collect::<rapidhash::RapidHashSet<_>>();
    let mut seen = rapidhash::RapidHashSet::default();
    let mut jobs = Vec::new();
    for file in &previous.files {
        let normalized = normalize_logical_path(&file.path);
        if current.contains(&normalized) || !seen.insert(normalized) {
            continue;
        }
        let relative = crate::task_pool::fs_ops::path_safety::parse_safe_relative_path(
            "resource baseline state path",
            &file.path,
        )?;
        jobs.push((streaming_assets_root.join(relative), file.expectation()));
    }

    let protected_paths = std::sync::Arc::new(protected_paths);
    let prune_jobs = stream::iter(jobs)
        .map(|(path, expectation)| {
            let protected_paths = protected_paths.clone();
            async move {
                crate::compat_fs::run_blocking("resource baseline prune", move || {
                    // Protect every target claim, including paths owned by game_files
                    // and aliases through a relocated StreamingAssets directory.
                    if protected_paths.contains(&crate::artifact::physical_path_key(&path)) {
                        return Ok(false);
                    }
                    if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                        return Ok(false);
                    }
                    // A state record grants permission to remove only the exact artifact
                    // Griffr committed previously. Preserve user- or game-modified files.
                    if crate::task_pool::fs_ops::verify_artifact(
                        &path,
                        &expectation,
                        ArtifactSource::Existing,
                    )
                    .is_err()
                    {
                        return Ok(false);
                    }
                    std::fs::remove_file(&path).map_err(|source| Error::IoAt {
                        action: "remove file or directory",
                        path: path.clone(),
                        source,
                    })?;
                    Ok(true)
                })
                .await
            }
        })
        .buffered(super::RESOURCE_PRUNE_CONCURRENCY);
    futures_util::pin_mut!(prune_jobs);
    let mut removed_any = false;
    while let Some(removed) = prune_jobs.try_next().await? {
        removed_any |= removed;
    }

    if removed_any {
        remove_empty_dirs_recursive(streaming_assets_root.join("VFS")).await?;
    }
    Ok(())
}

async fn matching_pending(path: &Path, next: &ResourceBaselineState) -> Result<bool> {
    let Some(pending) = read_state(path).await? else {
        return Ok(false);
    };
    if &pending != next {
        return Err(Error::Message {
            context: "VFS state error: ",
            detail: format!(
                "Pending resource baseline plan at {} differs from the current release; finish or inspect the pending change before changing resource identity",
                path.display()
            ),
        });
    }
    Ok(true)
}

/// Reclaim obsolete managed resources after the update's archive/HDiff DAG
/// has finished and before the remaining integrity and resource tasks start.
/// The caller holds the installation write lock and has finished all patch
/// consumers. Do not publish manifests or change the committed baseline here.
/// Returns true when the update's prune pass has run, so final publication
/// must not repeat it without the complete target ownership set.
pub async fn prune_update_resources(
    content: &crate::ContentPlan,
    plan: &VfsTaskPlan,
) -> Result<bool> {
    let Some(identity) = plan.identity.as_ref() else {
        return Ok(false);
    };
    let root = content.install_root();
    let marker = {
        let root = root.to_path_buf();
        crate::compat_fs::run_blocking("read update marker", move || {
            crate::read_install_change(&root)
        })
        .await?
    };
    let Some(marker) = marker else {
        return Err(Error::Message {
            context: "VFS state error: ",
            detail: "Resource pruning requires an active install change".into(),
        });
    };
    // update also closes interrupted installs; leave their existing final
    // publication/prune order alone.
    if marker.kind != crate::InstallChangeKind::Update {
        return Ok(false);
    }
    let release = &content.snapshot().release;
    if !marker.sync_vfs
        || marker.resource_identity.as_ref() != Some(identity)
        || !marker.matches_release(
            &release.version,
            Some(&release.file_path),
            release.game_files_md5.as_deref(),
        )
        || !plan.streaming_assets_root.starts_with(root)
    {
        return Err(Error::Message {
            context: "VFS state error: ",
            detail: "Resource prune plan does not match the active update".into(),
        });
    }
    let next = resource_baseline_state(identity.clone(), &plan.managed_files);
    matching_pending(&pending_path(root), &next).await?;
    let previous = read_state(&state_path(root)).await?;
    if previous.is_none() {
        return Ok(true);
    }
    let paths = content
        .planned_files()
        .map(|file| file.physical_path.clone())
        .collect::<Vec<_>>();
    let protected = crate::compat_fs::run_blocking("resolve target resource claims", move || {
        Ok(paths
            .iter()
            .map(|path| crate::artifact::physical_path_key(path))
            .collect())
    })
    .await?;
    prune_previous_files(
        &plan.streaming_assets_root,
        previous.as_ref(),
        &plan.managed_files,
        protected,
    )
    .await?;
    Ok(true)
}

/// Publish a verified resource-baseline plan as one recoverable change.
/// Payload tasks must already have finished successfully before this call.
pub async fn finish_vfs_plan(
    install_root: &Path,
    plan: &VfsTaskPlan,
    prune_obsolete: bool,
) -> Result<()> {
    let Some(identity) = plan.identity.clone() else {
        // Package-only or an unsupported resource endpoint makes game_files
        // authoritative for this finished change. Revoke the old managed
        // deletion authority without touching any resource payload.
        remove_pending(&state_path(install_root)).await?;
        remove_pending(&pending_path(install_root)).await?;
        return Ok(());
    };

    let next = resource_baseline_state(identity, &plan.managed_files);
    let state_path = state_path(install_root);
    let pending_path = pending_path(install_root);
    compio::fs::create_dir_all(griffr_path(install_root))
        .await
        .map_err(|source| Error::IoAt {
            action: "create directory",
            path: griffr_path(install_root),
            source,
        })?;

    let previous = read_state(&state_path).await?;
    if !matching_pending(&pending_path, &next).await? {
        write_state(&pending_path, &next)?;
    }

    // Index manifests describe the finished payload set. Publish them after
    // payload closure, then prune only unchanged files from the previous
    // managed state and finally publish the new state.
    commit_vfs_manifests(&plan.manifest_commits)?;
    if prune_obsolete {
        prune_previous_files(
            &plan.streaming_assets_root,
            previous.as_ref(),
            &plan.managed_files,
            BTreeSet::new(),
        )
        .await?;
    }
    write_state(&state_path, &next)?;
    remove_pending(&pending_path).await
}

#[cfg(test)]
mod tests {
    use md5::Digest;

    use super::*;

    fn update_fixture(root: &Path) -> (crate::ContentPlan, VfsTaskPlan, crate::InstallChangeState) {
        use griffr_hypergryph_api::{GameFileEntry, PackageInfo};

        let streaming = root.join("Endfield_Data/StreamingAssets");
        let old_md5 = griffr_core::to_hex(&md5::Md5::digest(b"same"));
        let file = |path: &str| ManagedResourceFile {
            path: path.into(),
            size: 4,
            md5: old_md5.clone(),
        };
        let identity = |version: &str| ResourceIdentity {
            res_version: version.into(),
            manifests: Vec::new(),
        };
        let previous = ResourceBaselineState {
            identity: identity("r1"),
            files: [
                "VFS/obsolete.bin",
                "VFS/modified.bin",
                "VFS/core.bin",
                "VFS/retained.bin",
                "VFS/missing.bin",
            ]
            .into_iter()
            .map(file)
            .collect(),
        };
        std::fs::create_dir_all(streaming.join("VFS")).unwrap();
        std::fs::create_dir_all(griffr_path(root)).unwrap();
        for old in &previous.files {
            if old.path != "VFS/missing.bin" {
                std::fs::write(streaming.join(&old.path), b"same").unwrap();
            }
        }
        std::fs::write(streaming.join("VFS/modified.bin"), b"user").unwrap();
        std::fs::write(streaming.join("VFS/unowned.bin"), b"same").unwrap();
        std::fs::write(root.join("config.ini"), b"old metadata").unwrap();
        write_state(&state_path(root), &previous).unwrap();
        let managed_files = vec![file("VFS/retained.bin"), file("VFS/new.bin")];
        let claims = managed_files
            .iter()
            .map(|file| crate::ArtifactClaim::new(streaming.join(&file.path), file.expectation()))
            .collect::<Vec<_>>();
        let plan = VfsTaskPlan {
            streaming_assets_root: streaming,
            claims,
            managed_files,
            identity: Some(identity("r2")),
            ..Default::default()
        };
        let release_path = "https://example.invalid/files";
        let manifest = crate::GameManifestSnapshot {
            release: crate::ReleaseIdentity {
                version: "1.1".into(),
                file_path: release_path.into(),
                game_files_md5: None,
            },
            package: PackageInfo {
                packs: Vec::new(),
                total_size: "4".into(),
                file_path: release_path.into(),
                game_files_md5: None,
            },
            entries: vec![GameFileEntry {
                path: "Endfield_Data/StreamingAssets/VFS/core.bin".into(),
                size: 4,
                md5: old_md5,
            }],
            encrypted_game_files: Default::default(),
        };
        let content = crate::ContentPlan::from_snapshot(root, manifest, &plan.claims).unwrap();
        let marker = crate::InstallChangeState::new(
            crate::InstallChangeKind::Update,
            crate::InstallChangeSource::PatchArchive,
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
            true,
        )
        .with_game_files_path(release_path)
        .with_resource_identity(plan.identity.clone());
        (content, plan, marker)
    }

    #[compio::test]
    async fn update_prunes_before_repair_and_preserves_target_claims_on_resume() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (content, plan, marker) = update_fixture(root);
        let _lock = crate::InstallWriteLock::acquire(root).await.unwrap();
        crate::start_install_change(root, &marker).unwrap();
        let previous = std::fs::read(state_path(root)).unwrap();
        let streaming = &plan.streaming_assets_root;

        // The obsolete bytes disappear before any new resource is written.
        assert!(prune_update_resources(&content, &plan).await.unwrap());
        assert!(!streaming.join("VFS/obsolete.bin").exists());
        assert!(!streaming.join("VFS/new.bin").exists());
        assert_eq!(std::fs::read(state_path(root)).unwrap(), previous);
        assert!(!pending_path(root).exists());
        assert_eq!(
            std::fs::read(root.join("config.ini")).unwrap(),
            b"old metadata"
        );
        assert_eq!(
            crate::read_install_change(root)
                .unwrap()
                .unwrap()
                .target_version,
            "1.1"
        );
        assert_eq!(
            std::fs::read(streaming.join("VFS/modified.bin")).unwrap(),
            b"user"
        );
        for path in ["VFS/core.bin", "VFS/retained.bin", "VFS/unowned.bin"] {
            assert_eq!(std::fs::read(streaming.join(path)).unwrap(), b"same");
        }

        // Simulate stopping after reclamation, before resource closure.
        // The original committed state still supplies the deletion authority;
        // missing files are harmless and no new recovery journal is required.
        assert!(prune_update_resources(&content, &plan).await.unwrap());
        std::fs::write(streaming.join("VFS/new.bin"), b"same").unwrap();
        finish_vfs_plan(root, &plan, false).await.unwrap();
        assert_eq!(
            read_state(&state_path(root)).await.unwrap().unwrap().files,
            plan.managed_files
        );
        assert!(!pending_path(root).exists());
        assert!(streaming.join("VFS/core.bin").exists());
        assert!(streaming.join("VFS/modified.bin").exists());
        assert!(streaming.join("VFS/unowned.bin").exists());
    }

    #[compio::test]
    async fn update_prune_requires_matching_active_resource_plan() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (content, plan, marker) = update_fixture(root);
        let obsolete = plan.streaming_assets_root.join("VFS/obsolete.bin");
        assert!(prune_update_resources(&content, &plan).await.is_err());
        assert!(obsolete.exists());

        let _lock = crate::InstallWriteLock::acquire(root).await.unwrap();
        crate::start_install_change(root, &marker).unwrap();
        let mut mismatched = plan.clone();
        mismatched.identity.as_mut().unwrap().res_version = "other".into();
        assert!(prune_update_resources(&content, &mismatched).await.is_err());
        assert!(obsolete.exists());

        let previous = read_state(&state_path(root)).await.unwrap().unwrap();
        write_state(&pending_path(root), &previous).unwrap();
        assert!(prune_update_resources(&content, &plan).await.is_err());
        assert!(obsolete.exists());
        assert!(!prune_update_resources(&content, &VfsTaskPlan::default())
            .await
            .unwrap());
        assert!(obsolete.exists());
    }

    #[compio::test]
    async fn prune_preserves_modified_previous_resource() {
        let temp = tempfile::tempdir().unwrap();
        let streaming = temp.path().join("StreamingAssets");
        let unchanged = streaming.join("VFS/unchanged.bin");
        let modified = streaming.join("VFS/modified.bin");
        std::fs::create_dir_all(unchanged.parent().unwrap()).unwrap();
        std::fs::write(&unchanged, b"same").unwrap();
        std::fs::write(&modified, b"user").unwrap();
        let expected_md5 = griffr_core::to_hex(&md5::Md5::digest(b"same"));
        let previous = ResourceBaselineState {
            identity: ResourceIdentity {
                res_version: "r1".to_string(),
                manifests: Vec::new(),
            },
            files: vec![
                ManagedResourceFile {
                    path: "VFS/unchanged.bin".to_string(),
                    md5: expected_md5.clone(),
                    size: 4,
                },
                ManagedResourceFile {
                    path: "VFS/modified.bin".to_string(),
                    md5: expected_md5,
                    size: 4,
                },
            ],
        };

        prune_previous_files(&streaming, Some(&previous), &[], BTreeSet::new())
            .await
            .unwrap();

        assert!(!unchanged.exists());
        assert!(modified.exists());
    }
}
