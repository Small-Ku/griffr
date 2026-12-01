use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::task_pool::fs_ops::path_safety::parse_safe_relative_path;

use super::{ASSET_STORAGE_METADATA_NAME, ASSET_STORAGE_OWNER_NAME};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AssetStorageLayout {
    pub schema_version: u32,
    pub asset_link: PathBuf,
    pub external_asset_root: PathBuf,
    pub storage_id: String,
    pub install_root: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct AssetStorageOwner {
    schema_version: u32,
    storage_id: String,
    install_root: PathBuf,
}

impl AssetStorageLayout {
    pub const SCHEMA_VERSION: u32 = 1;
    const OWNER_SCHEMA_VERSION: u32 = 1;

    pub fn new_owned(
        install_root: &Path,
        asset_link: PathBuf,
        external_asset_root: PathBuf,
    ) -> Result<Self> {
        let canonical_install_root = canonical_existing_path(install_root)?;
        let canonical_external_root = canonical_existing_path(&external_asset_root)?;
        let storage_id = generate_storage_id(&canonical_install_root, &canonical_external_root);
        let layout = Self {
            schema_version: Self::SCHEMA_VERSION,
            asset_link,
            external_asset_root: canonical_external_root,
            storage_id,
            install_root: canonical_install_root,
        };
        layout.validate()?;
        Ok(layout)
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != Self::SCHEMA_VERSION {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: format!(
                    "Unsupported patch storage metadata schema version {}",
                    self.schema_version
                ),
            });
        }
        parse_safe_relative_path("external asset link", &self.asset_link.to_string_lossy())?;
        if !self.external_asset_root.is_absolute() {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: "External asset root must be an absolute path".to_string(),
            });
        }
        if self.storage_id.is_empty() {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: "External asset storage ID must not be empty".to_string(),
            });
        }
        if !self.install_root.is_absolute() {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: "External asset owner install root must be absolute".to_string(),
            });
        }
        Ok(())
    }

    /// Return true only when both the install-side metadata and the external
    /// root sentinel prove that the storage belongs to this exact install.
    pub fn owns_external_root(&self, install_root: &Path) -> Result<bool> {
        self.validate()?;
        let actual_install_root = canonical_existing_path(install_root)?;
        if actual_install_root != self.install_root {
            return Ok(false);
        }

        let owner_path = self.external_asset_root.join(ASSET_STORAGE_OWNER_NAME);
        let payload = match std::fs::read(&owner_path) {
            Ok(payload) => payload,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(source) => {
                return Err(Error::IoAt {
                    action: "open file",
                    path: owner_path,
                    source,
                })
            }
        };
        let owner: AssetStorageOwner = serde_json::from_slice(&payload)?;
        Ok(owner.schema_version == Self::OWNER_SCHEMA_VERSION
            && owner.storage_id == self.storage_id
            && owner.install_root == actual_install_root)
    }

    pub fn remove_owner_sentinel_if_owned(&self, install_root: &Path) -> Result<bool> {
        if !self.owns_external_root(install_root)? {
            return Ok(false);
        }
        let owner_path = self.external_asset_root.join(ASSET_STORAGE_OWNER_NAME);
        match std::fs::remove_file(&owner_path) {
            Ok(()) => Ok(true),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(Error::IoAt {
                action: "remove file",
                path: owner_path,
                source,
            }),
        }
    }

    fn owner(&self) -> AssetStorageOwner {
        AssetStorageOwner {
            schema_version: Self::OWNER_SCHEMA_VERSION,
            storage_id: self.storage_id.clone(),
            install_root: self.install_root.clone(),
        }
    }
}

pub fn read_asset_storage_layout(install_root: &Path) -> Result<Option<AssetStorageLayout>> {
    let path = install_root.join(ASSET_STORAGE_METADATA_NAME);
    if !path.is_file() {
        return Ok(None);
    }
    let storage_layout: AssetStorageLayout =
        serde_json::from_slice(&std::fs::read(&path).map_err(|source| Error::IoAt {
            action: "open file",
            path: path.clone(),
            source,
        })?)?;
    storage_layout.validate()?;
    Ok(Some(storage_layout))
}

pub(crate) fn write_asset_storage_layout(
    install_root: &Path,
    storage_layout: &AssetStorageLayout,
) -> Result<()> {
    storage_layout.validate()?;
    let owner = storage_layout.owner();
    std::fs::create_dir_all(&storage_layout.external_asset_root).map_err(|source| Error::IoAt {
        action: "create directory",
        path: storage_layout.external_asset_root.clone(),
        source,
    })?;
    let owner_path = storage_layout
        .external_asset_root
        .join(ASSET_STORAGE_OWNER_NAME);
    let owner_payload = serde_json::to_vec_pretty(&owner)?;
    crate::task_pool::fs_ops::write_atomic_bytes(&owner_path, &owner_payload)?;

    let path = install_root.join(ASSET_STORAGE_METADATA_NAME);
    let payload = serde_json::to_vec_pretty(storage_layout)?;
    crate::task_pool::fs_ops::write_atomic_bytes(&path, &payload)
}

fn canonical_existing_path(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path).map_err(|source| Error::IoAt {
        action: "canonicalize path",
        path: path.to_path_buf(),
        source,
    })
}

fn generate_storage_id(install_root: &Path, external_root: &Path) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let mut hasher = Md5::new();
    hasher.update(install_root.as_os_str().as_encoded_bytes());
    hasher.update([0]);
    hasher.update(external_root.as_os_str().as_encoded_bytes());
    hasher.update([0]);
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(now.to_le_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ownershipless_layout_is_rejected_without_mutation() {
        let temp = tempfile::tempdir().unwrap();
        let install = temp.path().join("install");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let keep = external.join("keep.bin");
        std::fs::write(&keep, b"unowned").unwrap();
        let metadata = install.join(ASSET_STORAGE_METADATA_NAME);
        let payload = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "asset_link": "Data/StreamingAssets",
            "external_asset_root": external,
        }))
        .unwrap();
        std::fs::write(&metadata, &payload).unwrap();
        assert!(read_asset_storage_layout(&install).is_err());
        assert_eq!(std::fs::read(&keep).unwrap(), b"unowned");
        assert_eq!(std::fs::read(&metadata).unwrap(), payload);
    }

    #[test]
    fn owner_sentinel_must_match_both_storage_and_install() {
        let temp = tempfile::tempdir().unwrap();
        let install = temp.path().join("install");
        let other_install = temp.path().join("other-install");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&other_install).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let layout = AssetStorageLayout::new_owned(
            &install,
            PathBuf::from("Data/StreamingAssets"),
            external,
        )
        .unwrap();
        write_asset_storage_layout(&install, &layout).unwrap();

        assert!(layout.owns_external_root(&install).unwrap());
        assert!(!layout.owns_external_root(&other_install).unwrap());
    }
}
