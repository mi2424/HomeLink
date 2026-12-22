//! Looking at the folders of a paired PC, so files can be fetched from a PC
//! nobody is sitting at.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// More than this many entries of one folder are not listed.
pub const MAX_ENTRIES: usize = 5000;
/// A listing larger than this is refused by the PC that asked for it.
pub const MAX_LISTING_BYTES: usize = 4 * 1024 * 1024;
/// How many files and folders one request may ask for.
pub const MAX_FETCH_PATHS: usize = 2000;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DirEntry {
    /// What to show: the file name, or a friendly name for a starting place.
    pub name: String,
    /// The full path on the PC that was asked.
    pub path: String,
    pub dir: bool,
    pub size: u64,
    /// Seconds since 1970, 0 when unknown.
    pub mtime: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Listing {
    /// The folder that was listed; empty for the list of starting places.
    pub path: String,
    /// Where "up" leads; `None` at the starting places.
    pub parent: Option<String>,
    pub entries: Vec<DirEntry>,
    /// True when the folder has more entries than were listed.
    pub truncated: bool,
}

fn folder(name: impl Into<String>, path: &Path) -> DirEntry {
    DirEntry { name: name.into(), path: path.to_string_lossy().into_owned(), dir: true, size: 0, mtime: 0 }
}

#[cfg(windows)]
fn drives() -> Vec<PathBuf> {
    // SAFETY: takes no arguments and only returns a bit mask.
    let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    (0..26u8)
        .filter(|bit| mask & (1 << bit) != 0)
        .map(|bit| PathBuf::from(format!("{}:\\", (b'A' + bit) as char)))
        .collect()
}

#[cfg(not(windows))]
fn drives() -> Vec<PathBuf> {
    vec![PathBuf::from("/")]
}

/// The starting places: the folder received files go to, the usual folders
/// of each person who uses the PC, and the drives.
fn roots(receive_dir: &Path) -> Vec<DirEntry> {
    let mut entries = Vec::new();
    if receive_dir.is_dir() {
        entries.push(folder("Received files", receive_dir));
    }
    let users = std::env::var_os("SystemDrive")
        .map(|drive| PathBuf::from(format!("{}\\Users", drive.to_string_lossy())))
        .unwrap_or_else(|| PathBuf::from("C:\\Users"));
    let mut people: Vec<PathBuf> = std::fs::read_dir(&users)
        .map(|list| list.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    people.sort();
    for person in people {
        let who = person.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if matches!(who.as_str(), "Default" | "Default User" | "All Users") {
            continue;
        }
        for place in ["Desktop", "Downloads", "Documents"] {
            let path = person.join(place);
            // A link (the old "Documents" names) would list the same folder twice.
            let real = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
            if real {
                entries.push(folder(format!("{place}  ({who})"), &path));
            }
        }
    }
    for drive in drives() {
        let label = drive.to_string_lossy().trim_end_matches('\\').to_string();
        entries.push(folder(format!("Drive {label}"), &drive));
    }
    entries
}

#[cfg(windows)]
fn hidden(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    meta.file_attributes() & (HIDDEN | SYSTEM) != 0
}

#[cfg(not(windows))]
fn hidden(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Lists one folder of this PC, or the starting places for an empty path.
/// Hidden and system files are left out.
pub fn list(path: &str, receive_dir: &Path) -> Result<Listing> {
    if path.trim().is_empty() {
        return Ok(Listing { entries: roots(receive_dir), ..Default::default() });
    }
    let dir = PathBuf::from(path);
    let read = std::fs::read_dir(&dir).with_context(|| format!("cannot open {}", dir.display()))?;
    let mut entries = Vec::new();
    let mut truncated = false;
    for entry in read.flatten() {
        // Follows links, so a shortcut folder opens like a folder.
        let Ok(meta) = std::fs::metadata(entry.path()) else { continue };
        if hidden(&meta) {
            continue;
        }
        if entries.len() >= MAX_ENTRIES {
            truncated = true;
            break;
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        entries.push(DirEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry.path().to_string_lossy().into_owned(),
            dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            mtime,
        });
    }
    entries.sort_by(|a, b| (!a.dir, a.name.to_lowercase()).cmp(&(!b.dir, b.name.to_lowercase())));
    // Above a drive are the starting places.
    let parent = dir.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Listing { path: dir.to_string_lossy().into_owned(), parent: Some(parent), entries, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_first_and_skips_nothing_visible() {
        let root = std::env::temp_dir().join(format!("homelink-browse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("zeta")).unwrap();
        std::fs::write(root.join("alpha.txt"), b"12345").unwrap();
        std::fs::write(root.join("Beta.txt"), b"1").unwrap();

        let listing = list(&root.to_string_lossy(), &root).unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["zeta", "alpha.txt", "Beta.txt"]);
        assert!(listing.entries[0].dir);
        assert_eq!(listing.entries[1].size, 5);
        assert_eq!(listing.parent.as_deref(), root.parent().map(|p| p.to_str().unwrap()));
        assert!(!listing.truncated);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn empty_path_gives_starting_places() {
        let here = std::env::temp_dir();
        let listing = list("", &here).unwrap();
        assert_eq!(listing.parent, None);
        assert_eq!(listing.entries[0].name, "Received files");
        assert!(listing.entries.iter().all(|e| e.dir));
        assert!(listing.entries.iter().any(|e| e.name.starts_with("Drive ")));
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        assert!(list("Z:\\no\\such\\folder\\here", Path::new(".")).is_err());
    }
}
