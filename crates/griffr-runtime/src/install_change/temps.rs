use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// A transaction may reclaim ordinary payload temporaries after its previous
/// writers have stopped. Private archive/patch/predownload caches and linked
/// directories have independent lifecycles and are not traversed.
pub(crate) fn reclaim_payload_temps(
    root: &Path,
    targets: &[PathBuf],
    include_resources: bool,
    completed: bool,
) -> Result<usize> {
    let targets = targets
        .iter()
        .filter_map(|path| {
            path.strip_prefix(root)
                .ok()
                .map(|relative| crate::normalize_logical_path(&relative.to_string_lossy()))
        })
        .collect::<HashSet<_>>();
    let mut dirs = vec![root.to_path_buf()];
    let mut removed = 0;
    while let Some(dir) = dirs.pop() {
        // A user-selected predownload directory can live inside the install
        // without using the default private namespace.
        if dir != root
            && dir
                .join(crate::patch_apply::PREDOWNLOAD_STAGE_METADATA_NAME)
                .exists()
        {
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(Error::IoAt {
                    action: "read directory",
                    path: dir,
                    source,
                })
            }
        };
        for entry in entries {
            let entry = entry.map_err(|source| Error::IoAt {
                action: "read directory",
                path: dir.clone(),
                source,
            })?;
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(source) => {
                    return Err(Error::IoAt {
                        action: "query file metadata/stat for",
                        path: entry.path(),
                        source,
                    })
                }
            };
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            // Avoid a separate stat and path normalization for every ordinary
            // payload file in a large install.
            if !file_type.is_dir()
                && !name.to_str().is_some_and(|name| {
                    name.starts_with('.')
                        && (name.ends_with(".griffr.part") || name.contains(".griffr.tmp."))
                })
            {
                continue;
            }
            let path = entry.path();
            let relative = path.strip_prefix(root).expect("entry below install root");
            let key = crate::normalize_logical_path(&relative.to_string_lossy());
            let first = key.split('/').next().unwrap_or_default();
            if matches!(first, ".griffr" | "vfs_files" | "vfs_patch") {
                continue;
            }
            if key.split('/').any(|component| component == "persistent") {
                continue;
            }
            if !include_resources
                && crate::is_resource_baseline_path(relative.to_string_lossy().as_ref())
            {
                continue;
            }
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(source) => {
                    return Err(Error::IoAt {
                        action: "query file metadata/stat for",
                        path,
                        source,
                    })
                }
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & 0x400 != 0 {
                    continue;
                }
            }
            if metadata.is_dir() {
                dirs.push(path);
                continue;
            }
            if !metadata.is_file() || targets.contains(&key) {
                continue;
            }
            let Some(name) = name.to_str() else { continue };
            let Some(name) = name.strip_prefix('.') else {
                continue;
            };
            let remove = if let Some(target) = name.strip_suffix(".griffr.part") {
                if target.is_empty() {
                    continue;
                }
                let dest = relative.with_file_name(target);
                if is_archive_volume_name(target)
                    && !targets.contains(&crate::normalize_logical_path(&dest.to_string_lossy()))
                {
                    continue;
                }
                if !include_resources && crate::is_resource_baseline_path(&dest.to_string_lossy()) {
                    continue;
                }
                completed
                    || !targets.contains(&crate::normalize_logical_path(&dest.to_string_lossy()))
            } else if let Some((target, id)) = name.rsplit_once(".griffr.tmp.") {
                let Some((pid, counter)) = id.split_once('.') else {
                    continue;
                };
                if target.is_empty() || counter.parse::<usize>().is_err() {
                    continue;
                }
                let Ok(pid) = pid.parse::<u32>() else {
                    continue;
                };
                let dest = relative.with_file_name(target);
                if is_archive_volume_name(target)
                    && !targets.contains(&crate::normalize_logical_path(&dest.to_string_lossy()))
                {
                    continue;
                }
                if !include_resources && crate::is_resource_baseline_path(&dest.to_string_lossy()) {
                    continue;
                }
                !other_process_may_be_alive(pid)
            } else {
                false
            };
            if remove {
                match std::fs::remove_file(&path) {
                    Ok(()) => removed += 1,
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => {
                        tracing::warn!(path = %path.display(), %error, "failed to reclaim obsolete payload temporary")
                    }
                }
            }
        }
    }
    Ok(removed)
}

// The transaction's own writers are quiescent at these call sites. A tmp
// bearing a different live PID is conservatively retained (including PID reuse).
fn is_archive_volume_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name.ends_with(".zip") {
        return true;
    }
    name.rsplit_once(".zip.").is_some_and(|(_, sequence)| {
        !sequence.is_empty() && sequence.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn other_process_may_be_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return false;
    }
    #[cfg(unix)]
    {
        if pid == 0 || pid > i32::MAX as u32 {
            return true;
        }
        let result = unsafe { libc::kill(pid as i32, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
        const SYNCHRONIZE: u32 = 0x00100000;
        let process = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            return std::io::Error::last_os_error().raw_os_error()
                != Some(ERROR_INVALID_PARAMETER as i32);
        }
        let alive = unsafe { WaitForSingleObject(process, 0) } != WAIT_OBJECT_0;
        unsafe { CloseHandle(process) };
        alive
    }
    #[cfg(not(any(unix, windows)))]
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(root: &Path, relative: &str) -> PathBuf {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"test").unwrap();
        path
    }

    #[test]
    fn transaction_reclaims_only_owned_payload_temporaries() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let keep = fixture(root, "data/.current.bin.griffr.part");
        let obsolete = fixture(root, "data/.obsolete.bin.griffr.part");
        let stale = fixture(
            root,
            &format!("data/.current.bin.griffr.tmp.{}.0", std::process::id()),
        );
        let normal = fixture(root, "data/ordinary.tmp");
        let malformed = fixture(root, "data/.fake.griffr.tmp.text.1");
        let planned = fixture(root, "data/.official.griffr.part");
        let private = fixture(root, ".griffr/patch/.base.griffr.part");
        let archive = fixture(root, ".griffr/archives/.bundle.griffr.part");
        let custom_stage = fixture(root, "custom-stage/.bundle.zip.001.griffr.part");
        let marked_stage = fixture(root, "marked-stage/.payload.griffr.part");
        fixture(
            root,
            &format!(
                "marked-stage/{}",
                crate::patch_apply::PREDOWNLOAD_STAGE_METADATA_NAME
            ),
        );
        let stage = fixture(root, "vfs_files/.payload.griffr.part");
        let persistent = fixture(root, "Game_Data/Persistent/VFS/.file.griffr.part");
        let resources = fixture(root, "Game_Data/StreamingAssets/VFS/.old.griffr.part");
        let index = fixture(
            root,
            "Game_Data/StreamingAssets/.index_main.json.griffr.part",
        );
        let targets = vec![root.join("data/current.bin"), planned.clone()];
        assert_eq!(
            reclaim_payload_temps(root, &targets, false, false).unwrap(),
            2
        );
        assert!(!obsolete.exists());
        assert!(!stale.exists());
        for path in [
            &keep,
            &normal,
            &malformed,
            &planned,
            &private,
            &archive,
            &custom_stage,
            &marked_stage,
            &stage,
            &persistent,
            &resources,
            &index,
        ] {
            assert!(path.exists(), "removed {}", path.display());
        }
        assert_eq!(
            reclaim_payload_temps(root, &targets, false, true).unwrap(),
            1
        );
        assert!(!keep.exists());
        assert!(resources.exists());
        assert!(index.exists());
        assert_eq!(
            reclaim_payload_temps(root, &targets, true, true).unwrap(),
            2
        );
        for path in [
            &normal,
            &malformed,
            &planned,
            &private,
            &archive,
            &custom_stage,
            &marked_stage,
            &stage,
            &persistent,
        ] {
            assert!(path.exists(), "removed {}", path.display());
        }
        assert_eq!(
            reclaim_payload_temps(root, &targets, true, true).unwrap(),
            0
        );
    }

    #[test]
    fn cleanup_does_not_follow_linked_directories() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("install");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        let file = fixture(&outside, ".keep.griffr.part");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("linked")).unwrap();
        #[cfg(windows)]
        {
            let result = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(root.join("linked"))
                .arg(&outside)
                .output()
                .unwrap();
            assert!(result.status.success(), "{:?}", result);
        }
        assert_eq!(reclaim_payload_temps(&root, &[], true, true).unwrap(), 0);
        assert!(file.exists());
    }
}
