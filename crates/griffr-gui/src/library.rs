use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// A registered installation identity obtained from the canonical CLI report.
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
pub fn location() -> Option<PathBuf> {
    dirs::config_dir().map(|p| p.join("griffr").join("launcher-library.json"))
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
    let bytes = serde_json::to_vec_pretty(&entries).map_err(|e| e.to_string())?;
    let parent = path.parent().ok_or("Missing config directory")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let tmp = parent.join(format!("library-{}.tmp", std::process::id()));
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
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
