//! History and bookmarks, persisted as JSON under the app data directory.
//!
//! Both files are written atomically (write then rename), like the session, so
//! a crash never leaves a truncated list. History is capped and keeps the most
//! recent visit of a URL seen twice in a row within [`MERGE_WINDOW_MS`].

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// How many visits history keeps before the oldest are dropped.
pub const DEFAULT_CAP: usize = 5_000;

/// Visits of the same URL closer than this are merged into one entry.
const MERGE_WINDOW_MS: u64 = 3_000;

/// One history visit or bookmark.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub url: String,
    pub title: String,
    /// Unix time in milliseconds.
    pub at: u64,
}

/// Milliseconds since the Unix epoch, 0 if the clock is before it.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn history_path(dir: &Path) -> PathBuf {
    dir.join("history.json")
}

fn bookmarks_path(dir: &Path) -> PathBuf {
    dir.join("bookmarks.json")
}

/// Reads a list; a missing file is an empty list and a corrupt one is moved
/// aside (`.corrupt`) so the app still starts and the data is not lost.
fn load_entries(path: &Path) -> Vec<Entry> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    match serde_json::from_str(&text) {
        Ok(entries) => entries,
        Err(_) => {
            let _ = std::fs::rename(path, path.with_extension("json.corrupt"));
            Vec::new()
        }
    }
}

/// Write then rename, so a crash never leaves a truncated file.
fn write_atomic(path: &Path, entries: &[Entry]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(entries).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// The in-memory history and bookmark lists, saved on every change.
pub struct Storage {
    dir: PathBuf,
    cap: usize,
    history: Vec<Entry>,
    bookmarks: Vec<Entry>,
}

impl Storage {
    pub fn open(dir: PathBuf) -> Self {
        Self::open_capped(dir, DEFAULT_CAP)
    }

    fn open_capped(dir: PathBuf, cap: usize) -> Self {
        let mut history = load_entries(&history_path(&dir));
        history.sort_by_key(|a| std::cmp::Reverse(a.at));
        history.truncate(cap);
        let bookmarks = load_entries(&bookmarks_path(&dir));
        Self {
            dir,
            cap,
            history,
            bookmarks,
        }
    }

    fn save_history(&self) -> Result<(), String> {
        write_atomic(&history_path(&self.dir), &self.history)
    }

    fn save_bookmarks(&self) -> Result<(), String> {
        write_atomic(&bookmarks_path(&self.dir), &self.bookmarks)
    }

    /// Records a visit, newest first, merging a repeat of the same URL seen
    /// within the merge window and dropping the oldest past the cap.
    pub fn record(&mut self, url: &str, title: &str, at: u64) -> Result<(), String> {
        let url = url.trim();
        if url.is_empty() {
            return Ok(());
        }
        let recent = self
            .history
            .iter()
            .position(|entry| entry.url == url && at.saturating_sub(entry.at) <= MERGE_WINDOW_MS);
        match recent {
            Some(index) => {
                let mut entry = self.history.remove(index);
                entry.title = title.to_string();
                entry.at = at;
                self.history.insert(0, entry);
            }
            None => self.history.insert(
                0,
                Entry {
                    url: url.to_string(),
                    title: title.to_string(),
                    at,
                },
            ),
        }
        self.history.truncate(self.cap);
        self.save_history()
    }

    /// Case-insensitive match on URL or title, newest first; an empty query
    /// returns the most recent entries.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Entry> {
        let needle = query.trim().to_lowercase();
        self.history
            .iter()
            .filter(|entry| {
                needle.is_empty()
                    || entry.url.to_lowercase().contains(&needle)
                    || entry.title.to_lowercase().contains(&needle)
            })
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn recent(&self, limit: usize) -> Vec<Entry> {
        self.history.iter().take(limit).cloned().collect()
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.history.clear();
        self.save_history()
    }

    pub fn bookmarks(&self) -> Vec<Entry> {
        self.bookmarks.clone()
    }

    /// Adds the URL if absent, removes it if present; returns whether it is
    /// bookmarked afterwards.
    pub fn toggle_bookmark(&mut self, url: &str, title: &str, at: u64) -> Result<bool, String> {
        let url = url.trim();
        if url.is_empty() {
            return Ok(false);
        }
        if let Some(index) = self.bookmarks.iter().position(|entry| entry.url == url) {
            self.bookmarks.remove(index);
            self.save_bookmarks()?;
            return Ok(false);
        }
        self.bookmarks.insert(
            0,
            Entry {
                url: url.to_string(),
                title: title.to_string(),
                at,
            },
        );
        self.save_bookmarks()?;
        Ok(true)
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|entry| entry.url == url.trim())
    }
}

/// Managed state for the history and bookmark commands.
pub struct Store(pub Mutex<Storage>);

impl Store {
    pub fn open(dir: PathBuf) -> Self {
        Self(Mutex::new(Storage::open(dir)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pell-storage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn history_and_bookmarks_round_trip() {
        let dir = temp_dir("round-trip");
        {
            let mut storage = Storage::open(dir.clone());
            storage
                .record("https://example.com", "Example", 1_000)
                .unwrap();
            storage
                .record("https://rust-lang.org", "Rust", 2_000)
                .unwrap();
            assert!(
                storage
                    .toggle_bookmark("https://example.com", "Example", 3_000)
                    .unwrap()
            );
        }
        let storage = Storage::open(dir.clone());
        let history = storage.recent(10);
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].url, "https://rust-lang.org");
        assert_eq!(history[1].title, "Example");
        assert_eq!(storage.bookmarks().len(), 1);
        assert!(storage.is_bookmarked("https://example.com"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn history_is_capped_newest_first() {
        let dir = temp_dir("cap");
        let mut storage = Storage::open_capped(dir.clone(), 3);
        for i in 0..5u64 {
            storage
                .record(
                    &format!("https://example.com/{i}"),
                    "Example",
                    (i + 1) * 10_000,
                )
                .unwrap();
        }
        let kept = storage.recent(10);
        assert_eq!(kept.len(), 3);
        assert_eq!(kept[0].url, "https://example.com/4");
        assert_eq!(kept[2].url, "https://example.com/2");
        // The cap is applied to the file too.
        assert_eq!(Storage::open_capped(dir.clone(), 3).recent(10).len(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn visits_within_the_window_merge() {
        let dir = temp_dir("dedupe");
        let mut storage = Storage::open(dir.clone());
        storage
            .record("https://example.com", "Example", 1_000)
            .unwrap();
        storage
            .record("https://example.com", "Example again", 2_000)
            .unwrap();
        let merged = storage.recent(10);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].title, "Example again");
        assert_eq!(merged[0].at, 2_000);
        // A visit after the window is a new entry.
        storage
            .record("https://example.com", "Later", 10_000)
            .unwrap();
        assert_eq!(storage.recent(10).len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn search_matches_url_and_title_case_insensitively() {
        let dir = temp_dir("search");
        let mut storage = Storage::open(dir.clone());
        storage
            .record("https://example.com/a", "Alpha", 1_000)
            .unwrap();
        storage
            .record("https://other.org/b", "Beta", 2_000)
            .unwrap();
        storage
            .record("https://example.com/c", "Gamma", 3_000)
            .unwrap();

        assert_eq!(storage.search("EXAMPLE", 10).len(), 2);
        assert_eq!(storage.search("beta", 10)[0].url, "https://other.org/b");
        assert_eq!(storage.search("", 2).len(), 2);
        assert_eq!(storage.search("", 2)[0].at, 3_000);
        assert!(storage.search("nothing here", 10).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clear_empties_history_but_keeps_bookmarks() {
        let dir = temp_dir("clear");
        let mut storage = Storage::open(dir.clone());
        storage
            .record("https://example.com", "Example", 1_000)
            .unwrap();
        storage
            .toggle_bookmark("https://example.com", "Example", 1_000)
            .unwrap();
        storage.clear().unwrap();
        assert!(storage.recent(10).is_empty());
        assert_eq!(storage.bookmarks().len(), 1);
        assert!(Storage::open(dir.clone()).recent(10).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
