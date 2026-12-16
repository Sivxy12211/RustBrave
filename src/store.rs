//! Local JSON storage: `%APPDATA%\rustbrave\history.json` and
//! `bookmarks.json`, written atomically (temp file + rename).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MAX_HISTORY: usize = 5000;
const MAX_BOOKMARKS: usize = 1000;
/// User-managed New Tab shortcuts. Bounded so the grid stays a grid
/// and a corrupt or hostile file cannot make the New Tab unbounded.
pub const MAX_SHORTCUTS: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub ts: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
    pub ts: i64,
}

/// One user-managed New Tab shortcut. Distinct from history-derived
/// "top sites": these survive history clearing and are never invented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shortcut {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub ts: i64,
}

/// Why a shortcut mutation was refused. The GUI turns these into the
/// inline message shown in the Add/Edit dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutError {
    InvalidUrl,
    Duplicate,
    Full,
    NotFound,
}

pub struct Store {
    dir: PathBuf,
    pub history: Vec<HistoryEntry>,
    pub bookmarks: Vec<Bookmark>,
    /// Display order is the vector order (drag-and-drop reorders it).
    pub shortcuts: Vec<Shortcut>,
}

impl Store {
    /// Load from the default data dir (see `default_dir`); missing or
    /// corrupt files simply start empty.
    pub fn load_default() -> Self {
        Self::load(&data_dir())
    }

    pub fn load(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            history: load_json(&dir.join("history.json")),
            bookmarks: load_json(&dir.join("bookmarks.json")),
            shortcuts: load_json(&dir.join("top_sites.json")),
        }
    }

    /// Record a visit. Consecutive repeats of the same URL update the
    /// title instead of adding a duplicate row.
    pub fn record_history(&mut self, url: &str, title: &str) {
        if let Some(last) = self.history.last_mut()
            && last.url == url
        {
            if !title.is_empty() {
                last.title = title.to_string();
            }
            let _ = self.save_history();
            return;
        }
        self.history.push(HistoryEntry {
            url: url.to_string(),
            title: title.to_string(),
            ts: now_unix(),
        });
        if self.history.len() > MAX_HISTORY {
            let excess = self.history.len() - MAX_HISTORY;
            self.history.drain(..excess);
        }
        let _ = self.save_history();
    }

    /// Update the title of the most recent entry for `url`; record a new
    /// entry when the navigation was missed (e.g. SPA route change).
    pub fn touch_title(&mut self, url: &str, title: &str) {
        if let Some(entry) = self.history.iter_mut().rev().find(|e| e.url == url) {
            if entry.title != title {
                entry.title = title.to_string();
                let _ = self.save_history();
            }
        } else if (url.starts_with("https://") || url.starts_with("http://")) && !title.is_empty() {
            self.record_history(url, title);
        }
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|b| b.url == url)
    }

    /// Returns true when the bookmark now exists, false when removed.
    pub fn toggle_bookmark(&mut self, title: &str, url: &str) -> bool {
        if let Some(pos) = self.bookmarks.iter().position(|b| b.url == url) {
            self.bookmarks.remove(pos);
            let _ = self.save_bookmarks();
            false
        } else {
            if self.bookmarks.len() >= MAX_BOOKMARKS {
                self.bookmarks.remove(0);
            }
            self.bookmarks.push(Bookmark {
                title: title.to_string(),
                url: url.to_string(),
                ts: now_unix(),
            });
            let _ = self.save_bookmarks();
            true
        }
    }

    /// Drop every history entry (clear-browsing-data).
    pub fn clear_history(&mut self) {
        self.history.clear();
        let _ = self.save_history();
    }

    /// Add a user-managed shortcut. Validation and title derivation are
    /// centralized in `core` so the GUI and the store cannot disagree.
    pub fn add_shortcut(&mut self, title: &str, url: &str) -> Result<usize, ShortcutError> {
        let Some(url) = crate::core::normalize_shortcut_url(url) else {
            return Err(ShortcutError::InvalidUrl);
        };
        if self.shortcuts.iter().any(|s| s.url == url) {
            return Err(ShortcutError::Duplicate);
        }
        if self.shortcuts.len() >= MAX_SHORTCUTS {
            return Err(ShortcutError::Full);
        }
        let title = crate::core::shortcut_title(title, &url);
        self.shortcuts.push(Shortcut {
            title,
            url,
            ts: now_unix(),
        });
        let _ = self.save_shortcuts();
        Ok(self.shortcuts.len() - 1)
    }

    /// Replace title and URL of an existing shortcut. Rejects a URL
    /// already used by a different slot.
    pub fn update_shortcut(
        &mut self,
        index: usize,
        title: &str,
        url: &str,
    ) -> Result<(), ShortcutError> {
        let Some(url) = crate::core::normalize_shortcut_url(url) else {
            return Err(ShortcutError::InvalidUrl);
        };
        if self
            .shortcuts
            .iter()
            .enumerate()
            .any(|(i, s)| i != index && s.url == url)
        {
            return Err(ShortcutError::Duplicate);
        }
        let Some(shortcut) = self.shortcuts.get_mut(index) else {
            return Err(ShortcutError::NotFound);
        };
        shortcut.title = crate::core::shortcut_title(title, &url);
        shortcut.url = url;
        let _ = self.save_shortcuts();
        Ok(())
    }

    /// Remove a shortcut and return it, so the UI can offer undo.
    pub fn remove_shortcut(&mut self, index: usize) -> Option<Shortcut> {
        if index >= self.shortcuts.len() {
            return None;
        }
        let removed = self.shortcuts.remove(index);
        let _ = self.save_shortcuts();
        Some(removed)
    }

    /// Re-insert a removed shortcut at its old position (undo).
    pub fn restore_shortcut(
        &mut self,
        index: usize,
        title: &str,
        url: &str,
    ) -> Result<usize, ShortcutError> {
        let Some(url) = crate::core::normalize_shortcut_url(url) else {
            return Err(ShortcutError::InvalidUrl);
        };
        if self.shortcuts.len() >= MAX_SHORTCUTS {
            return Err(ShortcutError::Full);
        }
        if self.shortcuts.iter().any(|s| s.url == url) {
            return Err(ShortcutError::Duplicate);
        }
        let at = index.min(self.shortcuts.len());
        self.shortcuts.insert(
            at,
            Shortcut {
                title: crate::core::shortcut_title(title, &url),
                url,
                ts: now_unix(),
            },
        );
        let _ = self.save_shortcuts();
        Ok(at)
    }

    /// Move a shortcut to a new position; the resulting order is saved.
    pub fn move_shortcut(&mut self, from: usize, to: usize) -> bool {
        if from >= self.shortcuts.len() || to >= self.shortcuts.len() || from == to {
            return false;
        }
        let shortcut = self.shortcuts.remove(from);
        self.shortcuts.insert(to, shortcut);
        let _ = self.save_shortcuts();
        true
    }

    fn save_history(&self) -> std::io::Result<()> {
        write_json_atomic(&self.dir.join("history.json"), &self.history)
    }

    fn save_bookmarks(&self) -> std::io::Result<()> {
        write_json_atomic(&self.dir.join("bookmarks.json"), &self.bookmarks)
    }

    fn save_shortcuts(&self) -> std::io::Result<()> {
        write_json_atomic(&self.dir.join("top_sites.json"), &self.shortcuts)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_search_engine")]
    pub search_engine: String,
    /// "light" | "dark" | "system" (default; resolved GUI-side).
    #[serde(default)]
    pub theme: String,
    /// Master ad/tracker blocker switch: "on" (default) | "off".
    #[serde(default = "default_blocker")]
    pub blocker: String,
    /// Sites with Shields down, keyed hosts (lowercase, www stripped).
    #[serde(default)]
    pub shields_off: Vec<String>,
    /// Fetch remote search suggestions while typing (default off: typed
    /// text goes to the search provider only when explicitly enabled).
    #[serde(default)]
    pub suggest_remote: bool,
    /// Lifetime count of requests the filter proxy has blocked.
    #[serde(default)]
    pub blocked_total: u64,
}

fn default_search_engine() -> String {
    "google".to_string()
}

fn default_blocker() -> String {
    "on".to_string()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            search_engine: "google".to_string(),
            theme: "system".to_string(),
            blocker: "on".to_string(),
            shields_off: Vec::new(),
            suggest_remote: false,
            blocked_total: 0,
        }
    }
}

/// The stored theme value, falling back to "system" for missing,
/// corrupt or wrong-typed values.
pub fn theme_of(settings: &Settings) -> &str {
    match settings.theme.as_str() {
        "light" | "dark" | "system" => settings.theme.as_str(),
        _ => "system",
    }
}

/// Whether the master blocker is on. Anything but an explicit "off"
/// (including missing/corrupt values) means on.
pub fn blocker_of(settings: &Settings) -> bool {
    settings.blocker != "off"
}

/// Whether Shields are down for an already-keyed host (see
/// `favicon::keyed_host`): lowercase, leading www. stripped.
pub fn shields_is_down(settings: &Settings, keyed_host: &str) -> bool {
    settings.shields_off.iter().any(|h| h == keyed_host)
}

impl Settings {
    pub fn load_default() -> Self {
        Self::load(&data_dir())
    }

    pub fn load(dir: &Path) -> Self {
        load_json(&dir.join("settings.json"))
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        write_json_atomic(&dir.join("settings.json"), self)
    }

    pub fn save_default(&self) -> std::io::Result<()> {
        self.save(&data_dir())
    }
}

pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUSTBRAVE_DATA_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Some(appdata) = std::env::var_os("APPDATA")
        && !appdata.is_empty()
    {
        return PathBuf::from(appdata).join("rustbrave");
    }
    std::env::temp_dir().join("rustbrave")
}

/// The optional New Tab wallpaper. Always JPEG (the Settings page
/// re-encodes the user's pick in a canvas) and capped by the receiver at
/// 2 MiB. Absence of the file means no wallpaper.
pub fn wallpaper_path() -> PathBuf {
    data_dir().join("wallpaper.jpg")
}

/// The one WebView2 user data folder for this data dir. Keeping it in
/// the app data tree means reinstall/update/rebuild cannot change the
/// profile and uninstall does not delete cookies by accident.
pub fn webview_data_dir() -> PathBuf {
    data_dir().join("webview2")
}

/// Version 1 stored the WebView2 profile next to the executable
/// (`<exe>.WebView2`, WebView2's default). Move that folder into the
/// stable data dir once. Move only — never delete: if the rename fails
/// (another instance holds it, or it is on another volume) the old
/// folder is left untouched and the next launch retries.
///
/// Sandboxed runs (`RUSTBRAVE_DATA_DIR`) never migrate: pointing a test
/// at a temp dir must not relocate the user's real profile.
pub fn migrate_webview_profile() -> Option<(PathBuf, PathBuf)> {
    if std::env::var_os("RUSTBRAVE_DATA_DIR").is_some_and(|value| !value.is_empty()) {
        return None;
    }
    let target = webview_data_dir();
    let exe = std::env::current_exe().ok()?;
    let name = exe.file_name()?.to_string_lossy().into_owned();
    let old = exe.parent()?.join(format!("{name}.WebView2"));
    move_profile(&old, &target).then_some((old, target))
}

/// Move `old` to `target` only when the target does not exist yet.
/// Returns true on a successful move; any failure leaves `old` alone.
pub fn move_profile(old: &Path, target: &Path) -> bool {
    if target.exists() || !old.is_dir() || old == target {
        return false;
    }
    if let Some(parent) = target.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    std::fs::rename(old, target).is_ok()
}

fn load_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    std::fs::read_to_string(path).map_or_else(
        |_| T::default(),
        |text| serde_json::from_str(&text).unwrap_or_default(),
    )
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::Store;
    use std::path::PathBuf;

    fn test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rustbrave-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn history_roundtrip_and_consecutive_dedup() {
        let dir = test_dir("history");
        let mut store = Store::load(&dir);
        store.record_history("https://example.com/", "Example");
        store.record_history("https://example.com/", "Example Title");
        store.record_history("https://rust-lang.org/", "Rust");
        assert_eq!(store.history.len(), 2);
        assert_eq!(store.history[0].title, "Example Title");

        let reloaded = Store::load(&dir);
        assert_eq!(reloaded.history, store.history);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn touch_title_updates_existing_and_records_missing() {
        let dir = test_dir("touch");
        let mut store = Store::load(&dir);
        store.record_history("https://example.com/", "");
        store.touch_title("https://example.com/", "Example");
        assert_eq!(store.history[0].title, "Example");
        store.touch_title("https://spa.example/route", "SPA Route");
        assert_eq!(store.history.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bookmark_toggle_roundtrip() {
        let dir = test_dir("bookmark");
        let mut store = Store::load(&dir);
        assert!(store.toggle_bookmark("Example", "https://example.com/"));
        assert!(store.is_bookmarked("https://example.com/"));
        let reloaded = Store::load(&dir);
        assert_eq!(reloaded.bookmarks.len(), 1);
        assert!(!store.toggle_bookmark("Example", "https://example.com/"));
        assert!(store.bookmarks.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_files_start_empty() {
        let dir = test_dir("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("history.json"), "not json").unwrap();
        let store = Store::load(&dir);
        assert!(store.history.is_empty() && store.bookmarks.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_missing_and_corrupt_default_to_google() {
        let dir = test_dir("settings-missing");
        assert_eq!(super::Settings::load(&dir).search_engine, "google");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), "not json").unwrap();
        assert_eq!(super::Settings::load(&dir).search_engine, "google");
        std::fs::write(dir.join("settings.json"), r#"{"search_engine":"bing"}"#).unwrap();
        assert_eq!(super::Settings::load(&dir).search_engine, "bing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_roundtrip() {
        let dir = test_dir("settings-roundtrip");
        let settings = super::Settings {
            search_engine: "duckduckgo".to_string(),
            theme: "dark".to_string(),
            blocker: "off".to_string(),
            shields_off: vec!["example.com".to_string()],
            suggest_remote: true,
            blocked_total: 42,
        };
        settings.save(&dir).unwrap();
        assert_eq!(super::Settings::load(&dir), settings);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocker_and_shields_defaults_and_fallbacks() {
        // Missing keys (pre-v1.5 settings files) default to blocker on.
        let dir = test_dir("settings-blocker-defaults");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), r#"{"search_engine":"brave"}"#).unwrap();
        let settings = super::Settings::load(&dir);
        assert!(super::blocker_of(&settings));
        assert!(settings.shields_off.is_empty());
        assert_eq!(settings.blocked_total, 0);
        assert!(!super::shields_is_down(&settings, "example.com"));

        // Explicit off, garbage value (falls back to on), shields membership.
        std::fs::write(dir.join("settings.json"), r#"{"blocker":"off"}"#).unwrap();
        assert!(!super::blocker_of(&super::Settings::load(&dir)));
        std::fs::write(dir.join("settings.json"), r#"{"blocker":"banana"}"#).unwrap();
        assert!(super::blocker_of(&super::Settings::load(&dir)));
        std::fs::write(
            dir.join("settings.json"),
            r#"{"shields_off":["example.com"]}"#,
        )
        .unwrap();
        let down = super::Settings::load(&dir);
        assert!(super::shields_is_down(&down, "example.com"));
        assert!(!super::shields_is_down(&down, "other.example"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_without_theme_key_still_parse() {
        let dir = test_dir("settings-no-theme");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), r#"{"search_engine":"brave"}"#).unwrap();
        let settings = super::Settings::load(&dir);
        assert_eq!(settings.search_engine, "brave");
        assert_eq!(super::theme_of(&settings), "system");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn theme_of_falls_back_on_bad_values() {
        let dir = test_dir("settings-bad-theme");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), r#"{"theme":"purple"}"#).unwrap();
        assert_eq!(super::theme_of(&super::Settings::load(&dir)), "system");
        assert_eq!(super::theme_of(&super::Settings::default()), "system");
        std::fs::write(dir.join("settings.json"), r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(super::theme_of(&super::Settings::load(&dir)), "dark");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_is_capped() {
        let dir = test_dir("cap");
        let mut store = Store::load(&dir);
        for i in 0..5000 {
            store.history.push(super::HistoryEntry {
                url: format!("https://example{i}.com/"),
                title: String::new(),
                ts: 0,
            });
        }
        store.record_history("https://last.example/", "Last");
        assert_eq!(store.history.len(), 5000);
        assert_eq!(store.history.last().unwrap().url, "https://last.example/");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_moves_into_the_data_dir_once() {
        let dir = test_dir("profile-move");
        let old = dir.join("rustbrave.exe.WebView2");
        let target = dir.join("webview2");
        std::fs::create_dir_all(old.join("EBWebView")).unwrap();
        std::fs::write(old.join("EBWebView").join("Cookies"), b"cookie").unwrap();
        assert!(super::move_profile(&old, &target));
        assert!(!old.exists());
        assert_eq!(
            std::fs::read(target.join("EBWebView").join("Cookies")).unwrap(),
            b"cookie"
        );
        // Second run: target exists, nothing moves and nothing is lost.
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("stale"), b"x").unwrap();
        assert!(!super::move_profile(&old, &target));
        assert!(old.join("stale").exists());
        assert_eq!(
            std::fs::read(target.join("EBWebView").join("Cookies")).unwrap(),
            b"cookie"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_move_never_deletes_on_failure() {
        let dir = test_dir("profile-no-target-parent");
        let old = dir.join("old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("keep"), b"x").unwrap();
        // A target whose parent is a file cannot be created; the old
        // folder must survive untouched.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let target = blocker.join("webview2");
        assert!(!super::move_profile(&old, &target));
        assert!(old.join("keep").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn webview_data_dir_sits_under_the_data_dir() {
        // RUSTBRAVE_DATA_DIR is process-global; only assert the shape
        // when the test runner has it set (live sandbox runs do).
        if let Some(dir) = std::env::var_os("RUSTBRAVE_DATA_DIR")
            && !dir.is_empty()
        {
            assert_eq!(
                super::webview_data_dir(),
                PathBuf::from(dir).join("webview2")
            );
        }
    }

    #[test]
    fn shortcuts_roundtrip_dedup_and_cap() {
        let dir = test_dir("shortcuts");
        let mut store = Store::load(&dir);
        assert_eq!(store.add_shortcut("", "example.com"), Ok(0));
        assert_eq!(store.shortcuts[0].title, "example.com");
        assert_eq!(
            store.add_shortcut("Dup", "https://example.com"),
            Err(super::ShortcutError::Duplicate)
        );
        assert_eq!(
            store.add_shortcut("Bad", "javascript:alert(1)"),
            Err(super::ShortcutError::InvalidUrl)
        );
        for i in 1..super::MAX_SHORTCUTS {
            store.add_shortcut("", &format!("site{i}.example")).unwrap();
        }
        assert_eq!(
            store.add_shortcut("", "overflow.example"),
            Err(super::ShortcutError::Full)
        );
        let reloaded = Store::load(&dir);
        assert_eq!(reloaded.shortcuts.len(), super::MAX_SHORTCUTS);
        assert_eq!(reloaded.shortcuts[0].url, "https://example.com");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shortcuts_edit_remove_undo_and_reorder() {
        let dir = test_dir("shortcuts-mutate");
        let mut store = Store::load(&dir);
        store.add_shortcut("One", "one.example").unwrap();
        store.add_shortcut("Two", "two.example").unwrap();
        store.add_shortcut("Three", "three.example").unwrap();
        assert_eq!(
            store.update_shortcut(1, "Two!", "https://two.example/path"),
            Ok(())
        );
        assert_eq!(store.shortcuts[1].title, "Two!");
        assert_eq!(
            store.update_shortcut(1, "Clash", "https://one.example"),
            Err(super::ShortcutError::Duplicate)
        );
        assert_eq!(
            store.update_shortcut(9, "Gone", "https://gone.example"),
            Err(super::ShortcutError::NotFound)
        );
        let removed = store.remove_shortcut(1).unwrap();
        assert_eq!(removed.title, "Two!");
        assert_eq!(store.shortcuts.len(), 2);
        assert_eq!(
            store.restore_shortcut(1, "Two!", "https://two.example/path"),
            Ok(1)
        );
        assert_eq!(store.shortcuts[1].url, "https://two.example/path");
        assert!(store.move_shortcut(2, 0));
        assert_eq!(store.shortcuts[0].url, "https://three.example");
        assert!(!store.move_shortcut(0, 9));
        let reloaded = Store::load(&dir);
        assert_eq!(reloaded.shortcuts[0].url, "https://three.example");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
