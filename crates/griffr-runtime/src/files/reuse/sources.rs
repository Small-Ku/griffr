use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use futures_util::{stream, StreamExt, TryStreamExt};

use rapidhash::RapidHashSet as HashSet;

use crate::error::{Error, Result};
use crate::{detect_local_install, LocalInstall};
use griffr_core::GameId;
use griffr_hypergryph_api::{GameFileEntry, GAME_FILES_NAME};

const PATH_INSPECTION_CONCURRENCY: usize = 8;

/// Inspect explicit reuse paths, reject incompatible games, and omit the
/// destination itself. Reused bytes are always checked against the target
/// manifest, so source version and channel do not decide file eligibility.
pub async fn inspect_reuse_installations(
    game_id: &GameId,
    destination: &Path,
    source_paths: &[PathBuf],
) -> Result<Vec<LocalInstall>> {
    let inspected = stream::iter(source_paths.iter())
        .map(|source_path| async move {
            detect_local_install(source_path)
                .await
                .map_err(|error| Error::Message {
                    context: "Configuration error: ",
                    detail: format!(
                        "Failed to inspect reuse source {}: {error}",
                        source_path.display()
                    ),
                })
        })
        .buffered(PATH_INSPECTION_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;

    let destination_key = install_path_key(destination);
    let mut seen = HashSet::default();
    let mut sources = Vec::new();
    for source in inspected {
        let source_game_id = source.require_known_game()?;
        if &source_game_id != game_id {
            return Err(Error::Message {
                context: "Configuration error: ",
                detail: format!(
                    "Reuse source {} is {}, expected {}",
                    source.install_path.display(),
                    source_game_id,
                    game_id
                ),
            });
        }
        let source_key = install_path_key(&source.install_path);
        if source_key != destination_key && seen.insert(source_key) {
            sources.push(source);
        }
    }

    Ok(sources)
}

fn install_path_key(path: &Path) -> String {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let normalized = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

/// Resolve compatible reuse inputs to install roots. Every candidate file is
/// verified against the target manifest before it can be linked or copied.
pub async fn resolve_file_reuse_roots(
    game_id: &GameId,
    destination: &Path,
    source_paths: &[PathBuf],
) -> Result<Vec<PathBuf>> {
    Ok(
        inspect_reuse_installations(game_id, destination, source_paths)
            .await?
            .into_iter()
            .map(|source| source.install_path)
            .collect(),
    )
}

/// Read the launcher-managed manifest for the currently installed release.
/// Missing metadata returns `Ok(None)` so callers can fall back to archives.
pub async fn read_local_game_files(install_path: &Path) -> Result<Option<Vec<GameFileEntry>>> {
    let path = install_path.join(GAME_FILES_NAME);
    let encrypted = match compio::fs::read(&path).await {
        Ok(data) => data,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(Error::IoAt {
                action: "read local game_files manifest from",
                path,
                source,
            })
        }
    };
    Ok(griffr_hypergryph_api::client::parse_game_files_owned(encrypted).map(Some)?)
}
