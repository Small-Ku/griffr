use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::{is_griffr_private_path, DELETE_FILES_MANIFEST_NAME};

use super::path_safety::parse_safe_relative_path;

fn parse_delete_files_entry(line: &str) -> Result<Option<PathBuf>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let relative = parse_safe_relative_path(DELETE_FILES_MANIFEST_NAME, trimmed)?;
    if is_griffr_private_path(&relative) {
        return Err(Error::Message {
            context: "Configuration error: ",
            detail: format!(
                "{} cannot delete private Griffr namespace {}",
                DELETE_FILES_MANIFEST_NAME,
                relative.display()
            ),
        });
    }
    Ok(Some(relative))
}

pub(crate) fn parse_delete_files_manifest(manifest: &str) -> Result<Vec<PathBuf>> {
    manifest
        .lines()
        .enumerate()
        .filter_map(|(line_idx, line)| match parse_delete_files_entry(line) {
            Ok(Some(relative)) => Some(Ok(relative)),
            Ok(None) => None,
            Err(err) => Some(Err(Error::Message {
                context: "Configuration error: ",
                detail: format!(
                    "Failed to parse {} line {}: {err}",
                    DELETE_FILES_MANIFEST_NAME,
                    line_idx + 1
                ),
            })),
        })
        .collect()
}

pub(crate) async fn apply_delete_files_manifest_async<F>(
    dest_root: &Path,
    progress_callback: Option<F>,
) -> Result<()>
where
    F: FnMut(&Path, usize, usize) + Send,
{
    let manifest_path = dest_root.join(DELETE_FILES_MANIFEST_NAME);
    match compio::fs::metadata(&manifest_path).await {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Ok(()),
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(Error::IoAt {
                action: "query file metadata/stat for",
                path: manifest_path,
                source,
            })
        }
    }

    let bytes = compio::fs::read(&manifest_path)
        .await
        .map_err(|source| Error::IoAt {
            action: "open file",
            path: manifest_path.clone(),
            source,
        })?;
    let manifest = String::from_utf8(bytes).map_err(|source| Error::IoAt {
        action: "open file",
        path: manifest_path.clone(),
        source: std::io::Error::new(ErrorKind::InvalidData, source),
    })?;
    let entries = parse_delete_files_manifest(&manifest)?;
    apply_delete_paths_async(dest_root, &entries, progress_callback).await?;
    compio::fs::remove_file(&manifest_path)
        .await
        .map_err(|source| Error::IoAt {
            action: "remove file or directory",
            path: manifest_path,
            source,
        })?;
    Ok(())
}

async fn apply_delete_paths_async<F>(
    dest_root: &Path,
    entries: &[PathBuf],
    mut progress_callback: Option<F>,
) -> Result<()>
where
    F: FnMut(&Path, usize, usize) + Send,
{
    let total_entries = entries.len();
    if total_entries > 0 {
        if let Some(callback) = progress_callback.as_mut() {
            callback(Path::new("."), 0, total_entries);
        }
    }

    for (index, relative) in entries.iter().enumerate() {
        let target_path = dest_root.join(relative);
        match compio::fs::symlink_metadata(&target_path).await {
            Ok(metadata) if metadata.is_dir() => {
                crate::remove_dir_all(target_path.clone()).await?;
            }
            Ok(_) => {
                compio::fs::remove_file(&target_path)
                    .await
                    .map_err(|source| Error::IoAt {
                        action: "remove file or directory",
                        path: target_path.clone(),
                        source,
                    })?;
            }
            Err(source) if source.kind() == ErrorKind::NotFound => {}
            Err(source) => {
                return Err(Error::IoAt {
                    action: "query file metadata/stat for",
                    path: target_path,
                    source,
                })
            }
        }
        if let Some(callback) = progress_callback.as_mut() {
            callback(relative, index + 1, total_entries);
        }
    }

    Ok(())
}

fn delete_error(detail: String) -> Error {
    Error::Message {
        context: "Delete list error: ",
        detail,
    }
}

/// Inspect only the listed path and its ancestors. A missing path, including
/// one below a file already written by an earlier update attempt, is absent.
/// Never follow a symlink or reparse point while resolving a delete path.
fn delete_path_metadata(root: &Path, relative: &Path) -> Result<Option<std::fs::Metadata>> {
    let mut path = root.to_path_buf();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        path.push(component.as_os_str());
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Ok(None)
            }
            Err(source) => {
                return Err(Error::IoAt {
                    action: "inspect delete path",
                    path,
                    source,
                })
            }
        };
        let linked = metadata.file_type().is_symlink();
        #[cfg(windows)]
        let linked = {
            use std::os::windows::fs::MetadataExt;
            linked || metadata.file_attributes() & 0x400 != 0
        };
        if linked {
            return Err(delete_error(format!(
                "Refusing linked delete path {}",
                path.display()
            )));
        }
        if components.peek().is_none() {
            return Ok(Some(metadata));
        }
        if !metadata.is_dir() {
            return Ok(None);
        }
    }
    Ok(None)
}

/// Apply only the official delete list before non-patch delivery starts.
/// The target plan protects files already written by an interrupted update.
/// No old game_files entry authorizes a deletion.
pub async fn apply_update_delete_paths(
    plan: &crate::ContentPlan,
    paths: Vec<PathBuf>,
) -> Result<usize> {
    let root = plan.install_root().to_path_buf();
    let targets = plan
        .planned_files()
        .filter_map(|file| file.physical_path.strip_prefix(&root).ok())
        .map(|path| crate::normalize_logical_path(&path.to_string_lossy()))
        .collect::<BTreeSet<_>>();
    apply_update_deletes(root, targets, paths).await
}

async fn apply_update_deletes(
    root: PathBuf,
    targets: BTreeSet<String>,
    paths: Vec<PathBuf>,
) -> Result<usize> {
    if paths.is_empty() {
        return Ok(0);
    }
    let (root, entries, empty_dirs) =
        crate::compat_fs::run_blocking("check update delete list", move || {
            let root = std::fs::canonicalize(&root).map_err(|source| Error::IoAt {
                action: "resolve install root",
                path: root.clone(),
                source,
            })?;
            let mut entries = BTreeMap::new();
            let mut empty_dirs = BTreeSet::new();
            for path in paths {
                let Some(relative) = parse_delete_files_entry(&path.to_string_lossy())? else {
                    continue;
                };
                let key = crate::normalize_logical_path(&relative.to_string_lossy());
                let first = key.split('/').next().unwrap_or_default();
                if relative
                    .components()
                    .any(|part| part.as_os_str().to_string_lossy().ends_with(['.', ' ']))
                {
                    return Err(delete_error(format!("Ambiguous delete path {key}")));
                }
                // The outer update owns launcher metadata; these are not payload deletes.
                if crate::is_launcher_metadata_path(first) {
                    continue;
                }
                if matches!(
                    first,
                    crate::PATCH_MANIFEST_NAME
                        | crate::PATCH_STAGE_DIR
                        | DELETE_FILES_MANIFEST_NAME
                        | crate::patch_apply::ASSET_STORAGE_METADATA_NAME
                        | crate::patch_apply::ASSET_STORAGE_OWNER_NAME
                ) {
                    return Err(delete_error(format!("Refusing control path {key}")));
                }
                if targets.contains(&key) {
                    return Err(delete_error(format!(
                        "Delete list conflicts with target file {key}"
                    )));
                }
                let prefix = format!("{key}/");
                let target_below = targets
                    .range(prefix.clone()..)
                    .next()
                    .is_some_and(|target| target.starts_with(&prefix));
                let metadata = delete_path_metadata(&root, &relative)?;
                // An old file may have become a directory after an earlier attempt.
                // Keep that directory and its new target children.
                if target_below && metadata.as_ref().is_some_and(|m| m.is_dir()) {
                    continue;
                }
                if metadata.is_some() {
                    entries.insert(key.clone(), relative.clone());
                }
                // If a target file replaces a directory, remove only empty parents
                // of explicitly listed paths. A nonempty directory remains an error.
                for parent in relative
                    .ancestors()
                    .skip(1)
                    .filter(|p| !p.as_os_str().is_empty())
                {
                    let parent_key = crate::normalize_logical_path(&parent.to_string_lossy());
                    if targets.contains(&parent_key) {
                        for dir in relative
                            .ancestors()
                            .skip(1)
                            .take_while(|p| p.starts_with(parent))
                        {
                            if delete_path_metadata(&root, dir)?.is_some_and(|m| m.is_dir()) {
                                empty_dirs.insert(dir.to_path_buf());
                            }
                        }
                        break;
                    }
                }
            }
            let mut entries = entries.into_values().collect::<Vec<_>>();
            entries.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
            let mut empty_dirs = empty_dirs.into_iter().collect::<Vec<_>>();
            empty_dirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
            Ok((root, entries, empty_dirs))
        })
        .await?;
    apply_delete_paths_async(&root, &entries, None::<fn(&Path, usize, usize)>).await?;
    for dir in empty_dirs {
        crate::remove_empty_dir(root.join(dir)).await?;
    }
    Ok(entries.len())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        apply_delete_files_manifest_async, parse_delete_files_entry, DELETE_FILES_MANIFEST_NAME,
    };

    #[test]
    fn parse_delete_files_entry_accepts_relative_paths() {
        let parsed =
            parse_delete_files_entry("Endfield_Data/StreamingAssets/VFS/ABC/file.chk").unwrap();
        assert_eq!(
            parsed,
            Some(PathBuf::from(
                "Endfield_Data/StreamingAssets/VFS/ABC/file.chk"
            ))
        );
    }

    #[test]
    fn parse_delete_files_entry_rejects_escape_paths() {
        let err = parse_delete_files_entry("..\\outside.txt").unwrap_err();
        assert!(err.to_string().contains("unsupported path"));
    }

    #[test]
    fn parse_delete_files_entry_rejects_griffr_state() {
        let err = parse_delete_files_entry(".griffr/state.json").unwrap_err();
        assert!(err.to_string().contains("private Griffr namespace"));
    }

    #[test]
    fn parse_delete_files_entry_rejects_case_changed_private_state() {
        let err = parse_delete_files_entry(".GRIFFR\\PATCH\\PLAN.JSON").unwrap_err();
        assert!(err.to_string().contains("private Griffr namespace"));
    }

    #[compio::test]
    async fn update_deletes_only_listed_paths_and_preserves_replay_outputs() {
        use super::apply_update_deletes;
        use std::collections::BTreeSet;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        std::fs::write(root.join("listed.bin"), b"modified old content").unwrap();
        std::fs::write(root.join("unlisted.bin"), b"keep").unwrap();
        std::fs::write(root.join("config.ini"), b"committed").unwrap();
        std::fs::write(root.join("to-dir"), b"old file").unwrap();
        std::fs::create_dir_all(root.join("to-file/nested")).unwrap();
        std::fs::write(root.join("to-file/nested/old.bin"), b"old").unwrap();
        let targets = BTreeSet::from(["to-dir/new.bin".to_string(), "to-file".to_string()]);
        let paths = [
            "listed.bin",
            "config.ini",
            "to-dir",
            "to-file/nested/old.bin",
        ]
        .map(PathBuf::from)
        .to_vec();
        assert_eq!(
            apply_update_deletes(root.clone(), targets.clone(), Vec::new())
                .await
                .unwrap(),
            0
        );
        assert!(root.join("listed.bin").exists());
        assert_eq!(
            apply_update_deletes(root.clone(), targets.clone(), paths.clone())
                .await
                .unwrap(),
            3
        );
        assert!(!root.join("listed.bin").exists());
        assert!(!root.join("to-dir").exists());
        assert!(!root.join("to-file").exists());
        std::fs::create_dir(root.join("to-dir")).unwrap();
        std::fs::write(root.join("to-dir/new.bin"), b"target").unwrap();
        std::fs::write(root.join("to-file"), b"target").unwrap();
        assert_eq!(
            apply_update_deletes(root.clone(), targets, paths)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            std::fs::read(root.join("to-dir/new.bin")).unwrap(),
            b"target"
        );
        assert_eq!(std::fs::read(root.join("to-file")).unwrap(), b"target");
        assert_eq!(std::fs::read(root.join("unlisted.bin")).unwrap(), b"keep");
        assert_eq!(
            std::fs::read(root.join("config.ini")).unwrap(),
            b"committed"
        );
    }

    #[compio::test]
    async fn update_delete_conflict_stops_before_mutating_any_listed_path() {
        use super::apply_update_deletes;
        use std::collections::BTreeSet;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        std::fs::write(root.join("old.bin"), b"old").unwrap();
        std::fs::write(root.join("target.bin"), b"target").unwrap();
        for invalid in [
            "target.bin",
            ".griffr./state.json",
            "../outside.bin",
            ".griffr-storage.json",
        ] {
            let result = apply_update_deletes(
                root.clone(),
                BTreeSet::from(["target.bin".to_string()]),
                vec!["old.bin".into(), invalid.into()],
            )
            .await;
            assert!(result.is_err(), "{invalid}");
            assert!(root.join("old.bin").is_file());
            assert_eq!(std::fs::read(root.join("target.bin")).unwrap(), b"target");
        }
    }

    #[compio::test]
    async fn update_delete_does_not_remove_unlisted_directory_children() {
        use super::apply_update_deletes;
        use std::collections::BTreeSet;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        std::fs::create_dir(root.join("target")).unwrap();
        std::fs::write(root.join("target/old.bin"), b"old").unwrap();
        std::fs::write(root.join("target/user.bin"), b"user").unwrap();
        let result = apply_update_deletes(
            root.clone(),
            BTreeSet::from(["target".to_string()]),
            vec!["target/old.bin".into()],
        )
        .await;
        assert!(result.is_err());
        assert_eq!(
            std::fs::read(root.join("target/user.bin")).unwrap(),
            b"user"
        );
    }

    #[cfg(unix)]
    #[compio::test]
    async fn update_delete_rejects_parent_symlink_escape() {
        use super::apply_update_deletes;
        use std::collections::BTreeSet;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("install");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(temp.path().join("outside.bin"), b"outside").unwrap();
        std::os::unix::fs::symlink(temp.path(), root.join("link")).unwrap();
        let result =
            apply_update_deletes(root, BTreeSet::new(), vec!["link/outside.bin".into()]).await;
        assert!(result.is_err());
        assert_eq!(
            std::fs::read(temp.path().join("outside.bin")).unwrap(),
            b"outside"
        );
    }

    #[compio::test]
    async fn apply_delete_files_manifest_removes_listed_files_and_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let dest_root = temp.path().join("install");
        let obsolete_path = dest_root.join("Endfield_Data/Plugins/x86_64/libHAPI.dll");
        compio::fs::create_dir_all(obsolete_path.parent().unwrap())
            .await
            .unwrap();
        compio::fs::write(&obsolete_path, b"obsolete".to_vec())
            .await
            .0
            .unwrap();
        compio::fs::write(
            dest_root.join(DELETE_FILES_MANIFEST_NAME),
            b"Endfield_Data/Plugins/x86_64/libHAPI.dll\n".to_vec(),
        )
        .await
        .0
        .unwrap();

        let mut progress = Vec::new();
        apply_delete_files_manifest_async(
            &dest_root,
            Some(|path: &Path, finished: usize, total: usize| {
                progress.push((path.to_path_buf(), finished, total));
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            progress,
            vec![
                (PathBuf::from("."), 0, 1),
                (
                    PathBuf::from("Endfield_Data/Plugins/x86_64/libHAPI.dll"),
                    1,
                    1,
                ),
            ]
        );
        assert!(matches!(
            compio::fs::metadata(&obsolete_path).await,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound
        ));
        assert!(matches!(
            compio::fs::metadata(dest_root.join(DELETE_FILES_MANIFEST_NAME)).await,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound
        ));
    }
}
