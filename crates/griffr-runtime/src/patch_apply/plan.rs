use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::task_pool::fs_ops::path_safety::parse_safe_relative_path;
use crate::{griffr_patch_path, is_griffr_private_path};

use super::PATCH_PLAN_NAME;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PatchApplyOptions {
    pub work_dir: Option<PathBuf>,
    pub external_asset_root: Option<PathBuf>,
    /// Install-relative paths with an independent authoritative content closure.
    /// Only the outer update command may supply this transient delegation.
    #[serde(skip)]
    pub closure_paths: BTreeSet<String>,
}

impl PatchApplyOptions {
    fn normalize_absolute_path(path: &Path) -> Result<PathBuf> {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|source| Error::IoAt {
                    action: "query file metadata/stat for",
                    path: path.to_path_buf(),
                    source,
                })?
                .join(path)
        };
        let mut normalized = PathBuf::new();
        for component in absolute.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir if normalized.pop() => {}
                Component::ParentDir => {
                    return Err(Error::Message {
                        context: "Configuration error: ",
                        detail: format!("Path {} escapes its filesystem root", path.display()),
                    });
                }
                Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                    normalized.push(component.as_os_str());
                }
            }
        }
        Ok(normalized)
    }

    pub fn resolved_for_install(&self, install_root: &Path) -> Result<Self> {
        let install_root = Self::normalize_absolute_path(install_root)?;
        let work_dir = self
            .work_dir
            .as_deref()
            .map(Self::normalize_absolute_path)
            .transpose()?;
        let external_asset_root = self
            .external_asset_root
            .as_deref()
            .map(Self::normalize_absolute_path)
            .transpose()?;

        if let Some(work_dir) = work_dir.as_deref() {
            if work_dir.starts_with(&install_root) {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: format!(
                        "Patch work directory {} must be outside install root {}",
                        work_dir.display(),
                        install_root.display()
                    ),
                });
            }
        }
        if let Some(external_asset_root) = external_asset_root.as_deref() {
            if external_asset_root.starts_with(&install_root) {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: format!(
                        "External asset root {} must be outside install root {}",
                        external_asset_root.display(),
                        install_root.display()
                    ),
                });
            }
        }
        if let (Some(work_dir), Some(external_asset_root)) =
            (work_dir.as_deref(), external_asset_root.as_deref())
        {
            if work_dir.starts_with(external_asset_root)
                || external_asset_root.starts_with(work_dir)
            {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: format!(
                        "Patch work directory {} and external asset root {} must not overlap",
                        work_dir.display(),
                        external_asset_root.display()
                    ),
                });
            }
        }

        Ok(Self {
            work_dir,
            external_asset_root,
            closure_paths: self.closure_paths.clone(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlannedPatchSource {
    AlreadyPresent,
    Local {
        payload: PathBuf,
    },
    Hdiff {
        base: PathBuf,
        payload: PathBuf,
        base_md5: String,
        base_size: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannedPatchEntry {
    pub name: String,
    pub destination: PathBuf,
    pub expected_md5: String,
    pub expected_size: u64,
    pub source: PlannedPatchSource,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PatchPlan {
    pub schema_version: u32,
    pub install_root: PathBuf,
    pub stage_root: PathBuf,
    pub vfs_base_path: PathBuf,
    pub vfs_destination: PathBuf,
    pub work_dir: Option<PathBuf>,
    pub entries: Vec<PlannedPatchEntry>,
    pub delete_paths: Vec<PathBuf>,
    pub deferred_paths: Vec<PathBuf>,
}

// Only the manifest base may be empty: its wire meaning is the install root.
pub(super) fn resolve_patch_base_path(
    raw: &str,
    external_asset_root: Option<&Path>,
) -> Result<PathBuf> {
    if !raw.is_empty() {
        return parse_safe_relative_path("patch.json vfs_base_path", raw);
    }
    if external_asset_root.is_some() {
        return Err(Error::Message {
            context: "Configuration error: ",
            detail: "An install-root patch cannot relocate the entire install as external assets"
                .into(),
        });
    }
    Ok(PathBuf::new())
}

fn validate_root_patch_relative(label: &str, relative: &Path) -> Result<()> {
    let first = relative
        .components()
        .next()
        .ok_or_else(|| Error::Message {
            context: "Invalid path: ",
            detail: format!("{label} contains an empty path"),
        })?
        .as_os_str()
        .to_string_lossy()
        .to_ascii_lowercase();
    if is_griffr_private_path(relative)
        || crate::is_launcher_metadata_path(&first)
        || matches!(
            first.as_str(),
            crate::PATCH_MANIFEST_NAME
                | crate::DELETE_FILES_MANIFEST_NAME
                | crate::PATCH_STAGE_DIR
                | super::ASSET_STORAGE_METADATA_NAME
                | super::ASSET_STORAGE_OWNER_NAME
        )
        || relative.components().any(|component| {
            component
                .as_os_str()
                .to_string_lossy()
                .ends_with(['.', ' '])
        })
    {
        return Err(Error::Message {
            context: "Invalid path: ",
            detail: format!(
                "{label} overlaps a reserved install-root path or uses an ambiguous path: {}",
                relative.display()
            ),
        });
    }
    Ok(())
}

pub(super) fn parse_patch_entry_path(
    label: &str,
    raw: &str,
    root_relative: bool,
) -> Result<PathBuf> {
    let relative = parse_safe_relative_path(label, raw)?;
    if root_relative {
        validate_root_patch_relative(label, &relative)?;
    }
    Ok(relative)
}

fn validate_plan_relative(label: &str, path: &Path) -> Result<()> {
    let parsed = parse_safe_relative_path(label, &path.to_string_lossy())?;
    if parsed != path {
        return Err(Error::Message {
            context: "Configuration error: ",
            detail: format!(
                "{label} must be a normalized relative path: {}",
                path.display()
            ),
        });
    }
    Ok(())
}

impl PatchPlan {
    pub const SCHEMA_VERSION: u32 = 2;

    pub fn plan_path(&self) -> PathBuf {
        griffr_patch_path(&self.install_root).join(PATCH_PLAN_NAME)
    }

    pub(crate) fn is_extracted_manifest(&self) -> bool {
        self.stage_root == self.install_root.join(crate::PATCH_STAGE_DIR)
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != Self::SCHEMA_VERSION {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: format!(
                    "Unsupported patch plan schema version {}",
                    self.schema_version
                ),
            });
        }
        if !self.install_root.is_absolute()
            || !self.stage_root.is_absolute()
            || !self.vfs_destination.is_absolute()
            || self
                .work_dir
                .as_deref()
                .is_some_and(|path| !path.is_absolute())
        {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: "Patch plan contains a non-absolute runtime path".to_string(),
            });
        }
        if self.stage_root == self.install_root || self.install_root.starts_with(&self.stage_root) {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: format!(
                    "Patch staging directory {} must not be the install root or its ancestor",
                    self.stage_root.display()
                ),
            });
        }
        let root_relative = self.vfs_base_path.as_os_str().is_empty();
        if root_relative {
            if self.vfs_destination != self.install_root {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: "An install-root patch cannot relocate the entire install as external assets".into(),
                });
            }
        } else {
            validate_plan_relative("patch plan vfs_base_path", &self.vfs_base_path)?;
        }
        if is_griffr_private_path(&self.vfs_base_path) {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: "Patch VFS destination overlaps the private Griffr namespace".to_string(),
            });
        }
        let logical_vfs_root = self.install_root.join(&self.vfs_base_path);
        if [logical_vfs_root.as_path(), self.vfs_destination.as_path()]
            .iter()
            .any(|path| path.starts_with(&self.stage_root) || self.stage_root.starts_with(path))
            && !(root_relative && self.is_extracted_manifest())
        {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: "Patch staging and VFS destination overlap".to_string(),
            });
        }
        let mut names = BTreeSet::new();
        let mut destinations = BTreeSet::new();
        for entry in &self.entries {
            let relative = Path::new(&entry.name);
            validate_plan_relative("patch plan entry name", relative)?;
            if root_relative {
                validate_root_patch_relative("patch plan entry name", relative)?;
            }
            if entry.expected_md5.trim().is_empty() {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: format!(
                        "Patch plan entry {} has invalid expected metadata",
                        entry.name
                    ),
                });
            }
            if !names.insert(entry.name.clone()) || !destinations.insert(entry.destination.clone())
            {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: format!("Patch plan contains a duplicate writer for {}", entry.name),
                });
            }
            let expected_destination = self.vfs_destination.join(relative);
            if entry.destination != expected_destination {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: format!(
                        "Patch plan destination {} does not match expected {}",
                        entry.destination.display(),
                        expected_destination.display()
                    ),
                });
            }
            match &entry.source {
                PlannedPatchSource::AlreadyPresent => {}
                PlannedPatchSource::Local { payload } => {
                    validate_plan_relative("patch plan local payload", payload)?;
                }
                PlannedPatchSource::Hdiff {
                    base,
                    payload,
                    base_md5,
                    ..
                } => {
                    let valid_base =
                        base.strip_prefix(&self.vfs_destination)
                            .ok()
                            .and_then(|suffix| {
                                parse_patch_entry_path(
                                    "patch plan base",
                                    &suffix.to_string_lossy(),
                                    root_relative,
                                )
                                .ok()
                                .filter(|relative| relative == suffix)
                            });
                    if valid_base.is_none() {
                        return Err(Error::Message {
                            context: "Configuration error: ",
                            detail: format!(
                                "Patch plan base {} is outside VFS destination {}",
                                base.display(),
                                self.vfs_destination.display()
                            ),
                        });
                    }
                    validate_plan_relative("patch plan HDiff payload", payload)?;
                    if base_md5.trim().is_empty() {
                        return Err(Error::Message {
                            context: "Configuration error: ",
                            detail: format!(
                                "Patch plan base {} has invalid expected metadata",
                                base.display()
                            ),
                        });
                    }
                }
            }
        }

        let logical_outputs = self
            .entries
            .iter()
            .filter(|_| !self.delete_paths.is_empty())
            .map(|entry| {
                PathBuf::from(crate::artifact::physical_path_key(
                    &logical_vfs_root.join(&entry.name),
                ))
            })
            .collect::<BTreeSet<_>>();
        let mut delete_paths = BTreeSet::new();
        for relative in &self.delete_paths {
            validate_plan_relative("patch plan delete path", relative)?;
            if root_relative {
                validate_root_patch_relative("patch plan delete path", relative)?;
            }
            if is_griffr_private_path(relative) {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: format!(
                        "Patch plan cannot delete private Griffr namespace {}",
                        relative.display()
                    ),
                });
            }
            if !delete_paths.insert(relative) {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: format!(
                        "Patch plan contains duplicate delete path {}",
                        relative.display()
                    ),
                });
            }
            let target = self.install_root.join(relative);
            let key = PathBuf::from(crate::artifact::physical_path_key(&target));
            let contains_output = logical_outputs
                .range(key.clone()..)
                .next()
                .is_some_and(|output| output.starts_with(&key));
            if contains_output || self.stage_root.starts_with(&target) {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: format!("Patch plan deletes planned output {}", relative.display()),
                });
            }
        }
        for relative in &self.deferred_paths {
            validate_plan_relative("patch plan deferred path", relative)?;
            if is_griffr_private_path(relative) {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: format!(
                        "Patch plan cannot replace private Griffr namespace {}",
                        relative.display()
                    ),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PatchCheckReport {
    pub archive_uncompressed_bytes: u64,
    pub planned_extract_bytes: u64,
    pub estimated_final_growth_bytes: u64,
    pub estimated_install_peak_bytes: u64,
    pub estimated_vfs_peak_bytes: u64,
    pub estimated_work_bytes: u64,
    pub available_install_bytes: Option<u64>,
    pub available_vfs_bytes: Option<u64>,
    pub available_work_bytes: Option<u64>,
    pub patch_entries: usize,
    #[serde(default)]
    pub delegated_entries: Vec<String>,
    pub delete_entries: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_relative_patch_base_and_targets_are_distinct() {
        assert_eq!(resolve_patch_base_path("", None).unwrap(), PathBuf::new());
        assert!(resolve_patch_base_path("", Some(Path::new("external"))).is_err());
        for invalid in [" ", "/", "..", "../outside", "C:/outside"] {
            assert!(resolve_patch_base_path(invalid, None).is_err(), "{invalid}");
        }
        for invalid in [
            "",
            "../outside",
            ".GRIFFR/state.json",
            ".griffr./state.json",
            "vfs_files/payload",
            "config.ini",
            "PATCH.JSON",
            ".griffr-storage.json",
        ] {
            assert!(
                parse_patch_entry_path("entry", invalid, true).is_err(),
                "{invalid}"
            );
        }
        assert!(
            parse_patch_entry_path("entry", "Arknights_Data/StreamingAssets/AB/test.ab", true)
                .is_ok()
        );
    }

    #[test]
    fn root_relative_patch_plan_preserves_staging_and_storage_boundaries() {
        let temp = tempfile::tempdir().unwrap();
        let install_root = temp.path().join("install");
        let mut plan = PatchPlan {
            schema_version: PatchPlan::SCHEMA_VERSION,
            install_root: install_root.clone(),
            stage_root: temp.path().join("stage"),
            vfs_base_path: PathBuf::new(),
            vfs_destination: install_root.clone(),
            work_dir: None,
            entries: vec![PlannedPatchEntry {
                name: "data/entry.bin".into(),
                destination: install_root.join("data/entry.bin"),
                expected_md5: "0".repeat(32),
                expected_size: 1,
                source: PlannedPatchSource::AlreadyPresent,
            }],
            delete_paths: Vec::new(),
            deferred_paths: vec![PathBuf::from("config.ini")],
        };
        plan.validate().unwrap();
        plan.stage_root = install_root.join(crate::PATCH_STAGE_DIR);
        plan.validate().unwrap();
        plan.stage_root = install_root.join("unrelated");
        assert!(plan.validate().is_err());
        plan.stage_root = temp.path().join("stage");
        plan.vfs_destination = temp.path().join("external");
        assert!(plan.validate().is_err());
        plan.vfs_destination = install_root.clone();
        plan.entries[0].name = ".GRIFFR/state.json".into();
        plan.entries[0].destination = install_root.join(".GRIFFR/state.json");
        assert!(plan.validate().is_err());
    }

    #[test]
    fn persisted_paths_reject_rooted_payloads_and_controls() {
        let root = tempfile::tempdir().unwrap();
        let install_root = root.path().join("install");
        let mut plan = PatchPlan {
            schema_version: PatchPlan::SCHEMA_VERSION,
            install_root: install_root.clone(),
            stage_root: root.path().join("stage"),
            vfs_base_path: PathBuf::from("VFS"),
            vfs_destination: install_root.join("VFS"),
            work_dir: None,
            entries: Vec::new(),
            delete_paths: vec![PathBuf::from("/outside")],
            deferred_paths: Vec::new(),
        };
        assert!(plan.validate().is_err());
        plan.delete_paths.clear();
        plan.deferred_paths.push(PathBuf::from("/outside"));
        assert!(plan.validate().is_err());
        plan.deferred_paths.clear();
        plan.entries.push(PlannedPatchEntry {
            name: "entry.bin".into(),
            destination: plan.vfs_destination.join("entry.bin"),
            expected_md5: "0".repeat(32),
            expected_size: 1,
            source: PlannedPatchSource::Local {
                payload: PathBuf::from("/outside"),
            },
        });
        assert!(plan.validate().is_err());
    }

    #[test]
    fn plan_rejects_delete_of_griffr_state() {
        let temp = tempfile::tempdir().unwrap();
        let install_root = temp.path().join("install");
        let stage_root = temp.path().join("stage");
        let vfs_destination = install_root.join("Data/VFS");
        let plan = PatchPlan {
            schema_version: PatchPlan::SCHEMA_VERSION,
            install_root,
            stage_root,
            vfs_base_path: PathBuf::from("Data/VFS"),
            vfs_destination,
            work_dir: None,
            entries: Vec::new(),
            delete_paths: vec![PathBuf::from(".griffr/state.json")],
            deferred_paths: Vec::new(),
        };

        let error = plan.validate().unwrap_err();
        assert!(error.to_string().contains("private Griffr namespace"));
    }

    #[test]
    fn plan_rejects_deferred_replace_of_griffr_state() {
        let temp = tempfile::tempdir().unwrap();
        let install_root = temp.path().join("install");
        let stage_root = temp.path().join("stage");
        let vfs_destination = install_root.join("Data/VFS");
        let plan = PatchPlan {
            schema_version: PatchPlan::SCHEMA_VERSION,
            install_root,
            stage_root,
            vfs_base_path: PathBuf::from("Data/VFS"),
            vfs_destination,
            work_dir: None,
            entries: Vec::new(),
            delete_paths: Vec::new(),
            deferred_paths: vec![PathBuf::from(".GRIFFR").join("PATCH").join("PLAN.JSON")],
        };

        let error = plan.validate().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("replace private Griffr namespace"),
            "{error}"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn persisted_plan_rejects_non_native_separators() {
        let error = validate_plan_relative(
            "patch plan deferred path",
            Path::new(".GRIFFR\\PATCH\\PLAN.JSON"),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("normalized relative path"),
            "{error}"
        );
    }
}
