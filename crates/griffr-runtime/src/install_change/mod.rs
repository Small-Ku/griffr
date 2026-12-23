pub(crate) mod temps;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use griffr_core::GameTarget;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::paths::griffr_path;
use crate::task_pool::fs_ops::write_atomic_bytes;
use crate::ResourceIdentity;

pub const INSTALL_CHANGE_STATE_NAME: &str = "state.json";
const INSTALL_WRITE_LOCK_NAME: &str = "write.lock";

/// Command-lifetime ownership of writes to one installation. The stable
/// lock file is not a recovery marker and its presence does not block launch.
#[derive(Debug)]
pub struct InstallWriteLock {
    _file: std::fs::File,
    root: PathBuf,
}

impl InstallWriteLock {
    pub async fn acquire(install_root: &Path) -> Result<Self> {
        let root = install_root.to_path_buf();
        crate::compat_fs::run_blocking("lock installation", move || Self::acquire_sync(&root)).await
    }

    fn acquire_sync(root: &Path) -> Result<Self> {
        let path = griffr_path(root).join(INSTALL_WRITE_LOCK_NAME);
        crate::task_pool::fs_ops::path_safety::check_direct_path(root, &path)?;
        std::fs::create_dir_all(griffr_path(root))?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x00200000);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(Error::Message {
                context: "Install change error: ",
                detail: format!("Invalid installation lock {}", path.display()),
            });
        }
        file.try_lock().map_err(|error| Error::Message {
            context: "Install change error: ",
            detail: format!("Cannot acquire write lock for {}: {error}", root.display()),
        })?;
        Ok(Self {
            _file: file,
            root: root.to_path_buf(),
        })
    }

    /// Remove the installation or only its private state. Keep the stable lock
    /// name until every recursive deletion has finished. After removing the
    /// lock, only non-recursive directory removal is allowed: a new writer
    /// that creates a new installation must not be recursively deleted.
    pub async fn remove_install(self, detach: bool) -> Result<()> {
        crate::compat_fs::run_blocking("remove installation", move || {
            let root = self.root.clone();
            let private = griffr_path(&root);
            if !detach {
                remove_children_except(&root, crate::GRIFFR_DIR)?;
            }
            remove_children_except(&private, INSTALL_WRITE_LOCK_NAME)?;
            std::fs::remove_file(private.join(INSTALL_WRITE_LOCK_NAME))?;
            drop(self);
            std::fs::remove_dir(&private)?;
            if !detach {
                std::fs::remove_dir(&root)?;
            }
            Ok(())
        })
        .await
    }
}

fn name_matches(name: &std::ffi::OsStr, expected: &str) -> bool {
    if cfg!(windows) {
        name.to_string_lossy().eq_ignore_ascii_case(expected)
    } else {
        name == expected
    }
}

fn remove_children_except(directory: &Path, keep: &str) -> Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if name_matches(&entry.file_name(), keep) {
            continue;
        }
        // remove_dir_all does not follow directory symlinks/junctions.
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            #[cfg(windows)]
            if std::os::windows::fs::FileTypeExt::is_symlink_dir(&entry.file_type()?) {
                std::fs::remove_dir(entry.path())?;
                continue;
            }
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// A write lock by itself does not establish that the directory belongs to Griffr.
pub fn has_private_install_state(root: &Path) -> Result<bool> {
    let private = griffr_path(root);
    match std::fs::symlink_metadata(&private) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    crate::task_pool::fs_ops::path_safety::check_direct_path(root, &private)?;
    for entry in std::fs::read_dir(private)? {
        let entry = entry?;
        if !name_matches(&entry.file_name(), INSTALL_WRITE_LOCK_NAME) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A lock-only private directory does not make a fresh installation nonempty.
pub async fn install_has_entries(root: &Path) -> Result<bool> {
    let root = root.to_path_buf();
    crate::compat_fs::run_blocking("scan installation", move || {
        let entries = match std::fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            if !name_matches(&entry.file_name(), crate::GRIFFR_DIR) || !entry.file_type()?.is_dir()
            {
                return Ok(true);
            }
            for private in std::fs::read_dir(entry.path())? {
                let private = private?;
                if !name_matches(&private.file_name(), INSTALL_WRITE_LOCK_NAME)
                    || !private.file_type()?.is_file()
                    || private.metadata()?.len() != 0
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    })
    .await
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InstallChangeKind {
    Install,
    Update,
    Repair,
}

impl std::fmt::Display for InstallChangeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Repair => "repair",
        };
        f.write_str(value)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InstallChangeSource {
    FullArchive,
    PatchArchive,
    Manifest,
    Repair,
}

impl std::fmt::Display for InstallChangeSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match self {
            Self::FullArchive => "full_archive",
            Self::PatchArchive => "patch_archive",
            Self::Manifest => "manifest",
            Self::Repair => "repair",
        };
        f.write_str(value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstallChangeState {
    pub schema_version: u32,
    pub kind: InstallChangeKind,
    pub source: InstallChangeSource,
    pub target: GameTarget,
    pub from_version: Option<String>,
    pub target_version: String,
    pub game_files_md5: Option<String>,
    pub game_files_path: Option<String>,
    pub payload_md5s: Vec<String>,
    pub sync_vfs: bool,
    pub resource_identity: Option<ResourceIdentity>,
    pub start_time: String,
}

impl InstallChangeState {
    pub const SCHEMA_VERSION: u32 = 4;

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        kind: InstallChangeKind,
        source: InstallChangeSource,
        target: GameTarget,
        from_version: Option<String>,
        target_version: impl Into<String>,
        game_files_md5: Option<String>,
        payload_md5s: Vec<String>,
        sync_vfs: bool,
    ) -> Self {
        Self {
            schema_version: Self::SCHEMA_VERSION,
            kind,
            source,
            target,
            from_version,
            target_version: target_version.into(),
            game_files_md5: game_files_md5
                .filter(|value| !value.trim().is_empty())
                .map(|value| value.to_ascii_lowercase()),
            game_files_path: None,
            payload_md5s: payload_md5s
                .into_iter()
                .map(|value| value.to_ascii_lowercase())
                .collect(),
            sync_vfs,
            resource_identity: None,
            start_time: Utc::now().to_rfc3339(),
        }
    }

    pub fn with_game_files_path(mut self, path: impl Into<String>) -> Self {
        self.game_files_path = normalize_game_files_path(&path.into());
        self
    }

    pub fn with_resource_identity(mut self, identity: Option<ResourceIdentity>) -> Self {
        self.resource_identity = identity;
        self
    }

    pub fn state_path(install_root: &Path) -> PathBuf {
        griffr_path(install_root).join(INSTALL_CHANGE_STATE_NAME)
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != Self::SCHEMA_VERSION {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: format!(
                    "Unsupported install change schema version {}",
                    self.schema_version
                ),
            });
        }
        self.target.validate()?;
        if self.target_version.trim().is_empty() {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: "Install change target_version cannot be empty".to_string(),
            });
        }
        if self
            .from_version
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: "Install change from_version cannot be empty".to_string(),
            });
        }
        if matches!(
            self.kind,
            InstallChangeKind::Update | InstallChangeKind::Repair
        ) && self.from_version.is_none()
        {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: format!("Install change kind {} requires from_version", self.kind),
            });
        }
        if self.kind == InstallChangeKind::Repair
            && self.from_version.as_deref() != Some(self.target_version.as_str())
        {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: "Repair change must keep the same version".to_string(),
            });
        }
        let source_is_valid = match self.kind {
            InstallChangeKind::Install => matches!(
                self.source,
                InstallChangeSource::FullArchive | InstallChangeSource::Manifest
            ),
            InstallChangeKind::Update => true,
            InstallChangeKind::Repair => self.source == InstallChangeSource::Repair,
        };
        if !source_is_valid
            || (self.source == InstallChangeSource::PatchArchive
                && self.kind != InstallChangeKind::Update)
        {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: format!(
                    "Install change source {} is not valid for kind {}",
                    self.source, self.kind
                ),
            });
        }
        let _ = DateTime::parse_from_rfc3339(&self.start_time)?;
        if let Some(md5) = self.game_files_md5.as_deref() {
            validate_md5("game_files_md5", md5)?;
        }
        if self
            .game_files_path
            .as_deref()
            .is_some_and(|path| path.trim().is_empty())
        {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: "Install change game_files_path cannot be empty".to_string(),
            });
        }
        for md5 in &self.payload_md5s {
            validate_md5("payload_md5s", md5)?;
        }
        if let Some(identity) = self.resource_identity.as_ref() {
            if identity.res_version.trim().is_empty() {
                return Err(Error::Message {
                    context: "Configuration error: ",
                    detail: "Resource identity version cannot be empty".to_string(),
                });
            }
            for manifest in &identity.manifests {
                if manifest.logical_path.trim().is_empty() {
                    return Err(Error::Message {
                        context: "Configuration error: ",
                        detail: "Resource manifest identity path cannot be empty".to_string(),
                    });
                }
                validate_md5("resource manifest md5", &manifest.md5)?;
            }
        }
        Ok(())
    }

    pub fn matches_install(&self, target: &GameTarget) -> bool {
        &self.target == target
    }

    pub fn same_install(&self, other: &Self) -> bool {
        self.target == other.target
    }

    pub fn same_change(&self, other: &Self) -> bool {
        self.same_install(other)
            && self.kind == other.kind
            && self.source == other.source
            && self.from_version == other.from_version
            && self.target_version == other.target_version
            && self.game_files_md5 == other.game_files_md5
            && self.game_files_path == other.game_files_path
            && self.payload_md5s == other.payload_md5s
            && self.sync_vfs == other.sync_vfs
            && self.resource_identity == other.resource_identity
    }

    /// Return whether the live API response still identifies the same target
    /// release as this marker. The target version is always required. When the
    /// marker captured a `game_files` digest, the live manifest must keep the
    /// same digest as well; this prevents a stale marker from silently using a
    /// newer release manifest under the old target label.
    pub fn matches_release(
        &self,
        target_version: &str,
        game_files_path: Option<&str>,
        game_files_md5: Option<&str>,
    ) -> bool {
        if self.target_version != target_version {
            return false;
        }
        if let Some(expected) = self.game_files_path.as_deref() {
            if game_files_path
                .and_then(normalize_game_files_path)
                .as_deref()
                != Some(expected)
            {
                return false;
            }
        }
        match self.game_files_md5.as_deref() {
            Some(expected) => game_files_md5
                .map(str::to_ascii_lowercase)
                .is_some_and(|actual| actual == expected),
            None => true,
        }
    }

    fn can_advance_to(&self, next: &Self) -> bool {
        if !self.same_install(next) {
            return false;
        }
        // Keep one deterministic resource plan for an in-flight target. The
        // endpoint is probed again on every command, but newly available or
        // changed resource metadata under the same target must not silently
        // replace the marker that guarded earlier writes.
        if self.target_version == next.target_version
            && (self.sync_vfs != next.sync_vfs || self.resource_identity != next.resource_identity)
        {
            return false;
        }
        match (self.kind, next.kind) {
            (InstallChangeKind::Install, InstallChangeKind::Install) => {
                self.target_version != next.target_version
                    || self.game_files_md5 == next.game_files_md5
            }
            (InstallChangeKind::Update, InstallChangeKind::Update)
                if self.from_version == next.from_version
                    && self.target_version == next.target_version =>
            {
                true
            }
            (InstallChangeKind::Repair, InstallChangeKind::Repair)
                if self.from_version == next.from_version
                    && self.target_version == next.target_version =>
            {
                true
            }
            (
                InstallChangeKind::Install | InstallChangeKind::Update | InstallChangeKind::Repair,
                InstallChangeKind::Update,
            ) => {
                self.target_version != next.target_version
                    && (next.from_version.as_deref() == Some(self.target_version.as_str())
                        || next.from_version == self.from_version)
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallChangeStart {
    New,
    Resume,
    Advance,
}

pub fn read_install_change(install_root: &Path) -> Result<Option<InstallChangeState>> {
    let path = InstallChangeState::state_path(install_root);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(Error::IoAt {
                action: "open file",
                path,
                source,
            });
        }
    };
    let state: InstallChangeState = serde_json::from_slice(&bytes)?;
    state.validate()?;
    Ok(Some(state))
}

pub fn ensure_install_ready(install_root: &Path) -> Result<()> {
    let Some(state) = read_install_change(install_root)? else {
        return Ok(());
    };
    Err(Error::Message {
        context: "Launcher/Process error: ",
        detail: format!(
            "Game launch is blocked while {} change {} -> {} is unfinished at {}",
            state.kind,
            state.from_version.as_deref().unwrap_or("none"),
            state.target_version,
            install_root.display()
        ),
    })
}

pub fn start_install_change(
    install_root: &Path,
    requested: &InstallChangeState,
) -> Result<InstallChangeStart> {
    requested.validate()?;
    match read_install_change(install_root)? {
        Some(current) if current.same_change(requested) => Ok(InstallChangeStart::Resume),
        Some(current) if current.can_advance_to(requested) => {
            write_install_change(install_root, requested)?;
            Ok(InstallChangeStart::Advance)
        }
        Some(current) => Err(Error::Message {
            context: "Install change error: ",
            detail: format!(
                "Pending {} change {} -> {} from {} conflicts with requested {} change {} -> {} from {}",
                current.kind,
                current.from_version.as_deref().unwrap_or("none"),
                current.target_version,
                current.source,
                requested.kind,
                requested.from_version.as_deref().unwrap_or("none"),
                requested.target_version,
                requested.source,
            ),
        }),
        None => {
            write_install_change(install_root, requested)?;
            Ok(InstallChangeStart::New)
        }
    }
}

pub fn finish_install_change(install_root: &Path, expected: &InstallChangeState) -> Result<()> {
    let Some(current) = read_install_change(install_root)? else {
        return Err(Error::Message {
            context: "Install change error: ",
            detail: format!(
                "Install change marker is missing for {} target {}",
                expected.kind, expected.target_version
            ),
        });
    };
    if !current.same_change(expected) {
        return Err(Error::Message {
            context: "Install change error: ",
            detail: format!(
                "Install change marker for {} target {} does not match requested {} target {}",
                current.kind, current.target_version, expected.kind, expected.target_version
            ),
        });
    }

    let state_path = InstallChangeState::state_path(install_root);
    remove_stale_state_temps(&state_path)?;
    std::fs::remove_file(&state_path).map_err(|source| Error::IoAt {
        action: "remove file or directory",
        path: state_path.clone(),
        source,
    })?;
    if let Some(parent) = state_path.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

fn write_install_change(install_root: &Path, state: &InstallChangeState) -> Result<()> {
    state.validate()?;
    let path = InstallChangeState::state_path(install_root);
    let payload = serde_json::to_vec_pretty(state)?;
    write_atomic_bytes(&path, &payload)
}

fn remove_stale_state_temps(state_path: &Path) -> Result<()> {
    let Some(parent) = state_path.parent() else {
        return Ok(());
    };
    let Some(file_name) = state_path.file_name() else {
        return Ok(());
    };
    let prefix = format!(".{}.griffr.tmp.", file_name.to_string_lossy());
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(Error::IoAt {
                action: "read directory",
                path: parent.to_path_buf(),
                source,
            });
        }
    };
    for entry in entries {
        let entry = entry.map_err(|source| Error::IoAt {
            action: "read directory",
            path: parent.to_path_buf(),
            source,
        })?;
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        std::fs::remove_file(entry.path()).map_err(|source| Error::IoAt {
            action: "remove file or directory",
            path: entry.path(),
            source,
        })?;
    }
    Ok(())
}

fn normalize_game_files_path(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let end = value.find(['?', '#']).unwrap_or(value.len());
    let normalized = value[..end].trim_end_matches('/');
    (!normalized.is_empty()).then(|| normalized.to_string())
}

fn validate_md5(field: &str, value: &str) -> Result<()> {
    if value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(());
    }
    Err(Error::Message {
        context: "Configuration error: ",
        detail: format!("Install change {field} contains invalid MD5 {value:?}"),
    })
}

#[cfg(test)]
mod tests;
