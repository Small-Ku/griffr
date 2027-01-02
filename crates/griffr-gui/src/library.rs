use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// A registered installation identity obtained from the shared runtime.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub label: Option<String>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Entry(Entry),
    Legacy(PathBuf),
}
fn launcher_home() -> Option<PathBuf> {
    std::env::var_os("GRIFFR_LAUNCHER_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}
fn config_dir() -> Option<PathBuf> {
    launcher_home().or_else(|| dirs::config_dir().map(|p| p.join("griffr")))
}
pub(crate) fn cache_dir() -> Option<PathBuf> {
    launcher_home()
        .map(|p| p.join("cache"))
        .or_else(|| dirs::cache_dir().map(|p| p.join("griffr")))
}
pub fn location() -> Option<PathBuf> {
    config_dir().map(|p| p.join("launcher-library.json"))
}
pub fn read(path: &Path) -> Result<Vec<Entry>, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<Vec<Stored>>(&bytes)
            .map(|rows| {
                rows.into_iter()
                    .map(|r| match r {
                        Stored::Entry(e) => e,
                        Stored::Legacy(path) => Entry { path, label: None },
                    })
                    .collect()
            })
            .map_err(|e| e.to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    }
}
pub fn remember(path: &Path, entry: &Entry) -> Result<(), String> {
    let mut entries = read(path)?;
    if let Some(existing) = entries.iter_mut().find(|e| e.path == entry.path) {
        if existing == entry {
            return Ok(());
        }
        *existing = entry.clone();
    } else {
        entries.push(entry.clone())
    }
    write(path, &entries)
}

pub fn forget(path: &Path, target: &Path) -> Result<(), String> {
    let mut entries = read(path)?;
    entries.retain(|entry| entry.path != target);
    write(path, &entries)
}

pub fn restore_at(path: &Path, entry: &Entry, index: usize) -> Result<(), String> {
    let mut entries = read(path)?;
    if entries.iter().any(|e| e.path == entry.path) {
        return Ok(());
    }
    entries.insert(index.min(entries.len()), entry.clone());
    write(path, &entries)
}
fn write(path: &Path, entries: &[Entry]) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(entries).map_err(|e| e.to_string())?;
    let parent = path.parent().ok_or("Missing config directory")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let tmp = parent.join(format!("library-{}.tmp", std::process::id()));
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}
/// Launcher preferences are independent of game installation or updater state.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Preferences {
    pub resume_last_game: bool,
    pub locale: griffr_runtime::MediaLocale,
    pub last_game: Option<PathBuf>,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            resume_last_game: true,
            locale: Default::default(),
            last_game: None,
        }
    }
}
impl Preferences {
    pub fn location() -> Option<PathBuf> {
        config_dir().map(|p| p.join("launcher-preferences.json"))
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let parent = path.parent().ok_or("Missing config directory")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let tmp = parent.join(format!("preferences-{}.tmp", std::process::id()));
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preferences_round_trip_without_touching_library() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        assert_eq!(Preferences::load(&file).unwrap(), Preferences::default());
        let prefs = Preferences {
            resume_last_game: false,
            locale: griffr_runtime::MediaLocale::English,
            last_game: Some("example".into()),
        };
        prefs.save(&file).unwrap();
        assert_eq!(Preferences::load(&file).unwrap(), prefs);
        assert!(!dir.path().join("launcher-library.json").exists());
    }
    #[test]
    fn retains_and_deduplicates() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("lib.json");
        let a = Entry {
            path: "game1".into(),
            label: Some("Arknights · Bilibili".into()),
        };
        let b = Entry {
            path: "game2".into(),
            label: Some("Arknights · Official".into()),
        };
        remember(&p, &a).unwrap();
        remember(&p, &a).unwrap();
        remember(&p, &b).unwrap();
        assert_eq!(read(&p).unwrap(), vec![a.clone(), b.clone()]);
        forget(&p, &a.path).unwrap();
        assert_eq!(read(&p).unwrap(), vec![b.clone()]);
        restore_at(&p, &a, 0).unwrap();
        assert_eq!(read(&p).unwrap(), vec![a, b]);
    }
    #[test]
    fn legacy_paths_are_not_guessed_and_migrate_when_identified() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("lib.json");
        fs::write(&p, br#"["unknown"]"#).unwrap();
        assert_eq!(
            read(&p).unwrap(),
            vec![Entry {
                path: "unknown".into(),
                label: None
            }]
        );
        let entry = Entry {
            path: "unknown".into(),
            label: Some("Endfield · Bilibili".into()),
        };
        remember(&p, &entry).unwrap();
        assert_eq!(read(&p).unwrap(), vec![entry]);
    }
}
