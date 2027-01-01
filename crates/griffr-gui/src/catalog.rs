//! Native launcher projection of supported PC deployments.
use griffr_core::{ChannelId, ChannelPair, GameId, GameTarget, RegionId};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

pub fn targets(game: &GameId) -> Vec<GameTarget> {
    use RegionId::{Cn, En, Jp, Kr, Sg};
    let china = || {
        [ChannelId::CN_OFFICIAL, ChannelId::BILIBILI].map(|channel| {
            GameTarget::hypergryph(game.clone(), Cn, ChannelPair::new(channel, None)).unwrap()
        })
    };
    if game == &GameId::ENDFIELD {
        [
            ChannelId::SG_OFFICIAL,
            ChannelId::EPIC,
            ChannelId::GOOGLE_PLAY,
        ]
        .into_iter()
        .map(|sub_channel| {
            GameTarget::hypergryph(
                game.clone(),
                Sg,
                ChannelPair::new(ChannelId::SG_OFFICIAL, Some(sub_channel)),
            )
            .unwrap()
        })
        .chain(china())
        .collect()
    } else if game == &GameId::ARKNIGHTS {
        china()
            .into_iter()
            .chain([En, Jp, Kr].map(|region| GameTarget::yostar(game.clone(), region).unwrap()))
            .collect()
    } else {
        Vec::new()
    }
}

#[derive(Debug)]
pub enum DestinationError {
    AbsolutePathRequired,
    DedicatedFolderRequired,
    NotDirectory,
    RegisteredOverlap,
    Io(io::Error),
}

impl From<io::Error> for DestinationError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Resolve directory aliases before comparing the destination to the library.
/// The runtime checks install ownership under its write lock.
pub fn destination(path: &Path, registered: &[PathBuf]) -> Result<PathBuf, DestinationError> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(DestinationError::AbsolutePathRequired);
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(DestinationError::DedicatedFolderRequired);
    };
    let path = parent.canonicalize()?.join(name);
    let path = match fs::symlink_metadata(&path) {
        Ok(meta) if regular_directory(&meta) => path.canonicalize()?,
        Ok(_) => return Err(DestinationError::NotDirectory),
        Err(error) if error.kind() == io::ErrorKind::NotFound => path,
        Err(error) => return Err(error.into()),
    };
    if registered.iter().any(|registered| {
        let registered = canonicalize_registered(registered).unwrap_or_else(|| registered.clone());
        path.starts_with(&registered) || registered.starts_with(&path)
    }) {
        return Err(DestinationError::RegisteredOverlap);
    }
    Ok(path)
}

fn canonicalize_registered(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(resolved) => return Some(resolved.join(path.strip_prefix(ancestor).ok()?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        }
    }
    None
}

fn regular_directory(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_dir() && !metadata.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_targets_preserve_native_provider_identity() {
        let ak = targets(&GameId::ARKNIGHTS);
        let ef = targets(&GameId::ENDFIELD);
        assert_eq!(ak.iter().filter(|t| t.channels().is_none()).count(), 3);
        assert_eq!(ef.len(), 5);
        assert!(ef.iter().all(|t| t.channels().is_some()));
    }

    #[test]
    fn destination_rejects_registered_roots_and_children() {
        let temp = tempfile::tempdir().unwrap();
        let registered = [temp.path().join("installed")];
        fs::create_dir(&registered[0]).unwrap();
        assert!(destination(&registered[0], &registered).is_err());
        assert!(destination(&registered[0].join("nested"), &registered).is_err());
        assert!(matches!(
            destination(Path::new("relative"), &registered),
            Err(DestinationError::AbsolutePathRequired)
        ));
        assert!(destination(&temp.path().join("new"), &registered).is_ok());
        assert!(!temp.path().join("new").exists());
    }
    #[cfg(unix)]
    #[test]
    fn missing_registered_path_keeps_its_resolved_parent() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        fs::create_dir(&real).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();

        let registered = [alias.join("missing").join("install")];
        assert!(matches!(
            destination(&real.join("missing"), &registered),
            Err(DestinationError::RegisteredOverlap)
        ));
        assert!(!real.join("missing").exists());
    }
}
