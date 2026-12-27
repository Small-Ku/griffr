use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

pub(crate) fn parse_safe_relative_path(label: &str, raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid_path(label, "contains an empty path"));
    }

    let normalized_slashes = trimmed.replace('\\', "/");
    if normalized_slashes.starts_with("//") {
        return Err(invalid_path(
            label,
            &format!("contains unsupported path: {trimmed}"),
        ));
    }

    // Launcher and patch manifests use both separator styles and occasionally include
    // a leading slash (e.g. "/Arknights.exe"). Strip a single leading slash before normalization
    // so manifest root references resolve to relative paths inside the install root.
    let stripped = trimmed.strip_prefix(['/', '\\']).unwrap_or(trimmed);
    if stripped.is_empty() {
        return Err(invalid_path(label, "contains an empty path"));
    }

    let normalized = stripped.replace('\\', "/");
    if normalized.starts_with('/')
        || normalized
            .as_bytes()
            .get(1)
            .is_some_and(|byte| *byte == b':')
        || normalized.split('/').any(|part| part.contains(':'))
    {
        return Err(invalid_path(
            label,
            &format!("contains unsupported path: {trimmed}"),
        ));
    }

    let mut relative = PathBuf::new();
    for component in Path::new(&normalized).components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => relative.push(part),
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(invalid_path(
                    label,
                    &format!("contains unsupported path: {trimmed}"),
                ));
            }
        }
    }

    if relative.as_os_str().is_empty() {
        return Err(invalid_path(label, "contains an empty path"));
    }

    Ok(relative)
}

fn invalid_path(label: &str, detail: &str) -> Error {
    Error::Message {
        context: "Invalid path: ",
        detail: format!("{label} {detail}"),
    }
}

fn reject_link(path: &Path) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let linked = metadata.file_type().is_symlink();
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        linked || metadata.file_attributes() & 0x400 != 0
    };
    if linked {
        return Err(Error::Message {
            context: "Invalid path: ",
            detail: format!("Refusing direct write through link {}", path.display()),
        });
    }
    Ok(())
}

pub(crate) fn archive_direct_destination(
    root: Option<&Path>,
    normalized: &str,
    expected: Option<&griffr_hypergryph_api::GameFileEntry>,
) -> Option<PathBuf> {
    let (root, expected) = root.zip(expected)?;
    if crate::is_launcher_metadata_path(normalized)
        || crate::is_griffr_private_path(Path::new(normalized))
    {
        return None;
    }
    Some(root.join(&expected.path))
}

pub(crate) fn patch_direct_destination<'a>(
    plan: &crate::PatchPlan,
    entry: &crate::PlannedPatchEntry,
    root: Option<&'a Path>,
) -> Option<&'a Path> {
    root.filter(|root| {
        plan.install_root == *root
            && entry.destination.starts_with(root)
            && match &entry.source {
                crate::PlannedPatchSource::AlreadyPresent => false,
                crate::PlannedPatchSource::Local { .. } => true,
                crate::PlannedPatchSource::Hdiff { base, .. } => {
                    plan.work_dir.is_none()
                        && crate::artifact::physical_path_key(base)
                            != crate::artifact::physical_path_key(&entry.destination)
                }
            }
    })
}

pub(crate) fn check_direct_path(root: &Path, dest: &Path) -> Result<()> {
    let relative = dest.strip_prefix(root).map_err(|_| Error::Message {
        context: "Invalid path: ",
        detail: format!("Destination outside install root: {}", dest.display()),
    })?;
    let mut path = root.to_path_buf();
    for component in relative.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(Error::Message {
                context: "Invalid path: ",
                detail: format!("Invalid direct write path {}", dest.display()),
            });
        }
        path.push(component);
        reject_link(&path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_safe_relative_path;
    use std::path::PathBuf;

    #[test]
    fn parse_safe_relative_path_rejects_escape_and_absolute_paths() {
        for raw in [
            "..\\outside.ab",
            "../outside.ab",
            "/../outside.ab",
            "C:\\outside.ab",
            "\\\\server\\share\\outside.ab",
            "file.bin:stream",
        ] {
            let error = parse_safe_relative_path("manifest path", raw).unwrap_err();
            assert!(error.to_string().contains("unsupported path"));
        }
    }

    #[test]
    fn parse_safe_relative_path_normalizes_manifest_separators_and_leading_slashes() {
        assert_eq!(
            parse_safe_relative_path("manifest path", "Data\\sub/file.bin").unwrap(),
            PathBuf::from("Data").join("sub").join("file.bin")
        );
        assert_eq!(
            parse_safe_relative_path("manifest path", "/Arknights.exe").unwrap(),
            PathBuf::from("Arknights.exe")
        );
        assert_eq!(
            parse_safe_relative_path("manifest path", "\\Arknights_Data/boot.config").unwrap(),
            PathBuf::from("Arknights_Data").join("boot.config")
        );
    }
}
