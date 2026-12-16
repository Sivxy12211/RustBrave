//! Filter lists stored as text files under `<data dir>/filters`.
//!
//! The directory is the enable/disable switch: every valid `*.txt` file in
//! it is one enabled list, read in ASCII name order.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::core::{FilterSet, RuleCounts};
use crate::store::data_dir;

pub fn filters_dir() -> PathBuf {
    data_dir().join("filters")
}

const BUNDLED_EASYLIST: &str = include_str!("../assets/filters/easylist-mini.txt");
const BUNDLED_EASYPRIVACY: &str = include_str!("../assets/filters/easyprivacy-mini.txt");

/// Seed the bundled starter lists on GUI startup. Per-file (not
/// whole-directory) logic:
/// - a starter file that exists is never overwritten (user edits
///   survive);
/// - a starter file that was deleted is restored only while the
///   corresponding full list is absent, so existing installs do
///   get the bundled lists and users who upgraded to the full
///   EasyList/EasyPrivacy do not get the starter resurrected
///   alongside it.
///
/// Best-effort: failures are silent, matching `load_all`'s tolerance.
pub fn seed_bundled() {
    seed_bundled_in(&filters_dir());
}

fn seed_bundled_in(dir: &Path) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    for (mini, full, text) in [
        ("easylist-mini", "easylist", BUNDLED_EASYLIST),
        ("easyprivacy-mini", "easyprivacy", BUNDLED_EASYPRIVACY),
    ] {
        let mini_path = dir.join(format!("{mini}.txt"));
        let full_path = dir.join(format!("{full}.txt"));
        if !mini_path.exists() && !full_path.exists() {
            let _ = std::fs::write(&mini_path, text.as_bytes());
        }
    }
}

/// ASCII letters, digits, `.`, `_`, `-`; 1–64 characters.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub struct ListSummary {
    pub name: String,
    /// `Err(())` means the file exists but cannot be read as UTF-8.
    pub counts: Result<RuleCounts, ()>,
}

/// Brave adblock engine built from every list file (network matching
/// and cosmetic rules). Summaries/counts stay on the hand-written
/// parser above; request matching uses this engine.
pub fn load_engine() -> adblock::Engine {
    load_engine_in(&filters_dir())
}

pub fn load_engine_in(dir: &Path) -> adblock::Engine {
    let texts: Vec<String> = files_in(dir)
        .iter()
        .filter_map(|(_, path)| std::fs::read_to_string(path).ok())
        .collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    crate::core::engine_from_texts(&refs)
}

pub fn summaries() -> Vec<ListSummary> {
    summaries_in(&filters_dir())
}

pub fn summaries_in(dir: &Path) -> Vec<ListSummary> {
    files_in(dir)
        .into_iter()
        .map(|(name, path)| ListSummary {
            name,
            counts: std::fs::read_to_string(path)
                .map(|text| FilterSet::parse(&text).1)
                .map_err(|_| ()),
        })
        .collect()
}

/// `(name, path)` for every valid `.txt` file, ASCII name order.
fn files_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file()
            || !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
        {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if valid_name(name) {
            files.push((name.to_string(), path));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

#[derive(Debug)]
pub enum AddError {
    CannotRead(String),
    InvalidName(String),
    CannotWrite(String),
}

pub fn add(path: &Path) -> Result<(String, RuleCounts), AddError> {
    add_to(&filters_dir(), path)
}

pub fn add_to(dir: &Path, path: &Path) -> Result<(String, RuleCounts), AddError> {
    let text = std::fs::read_to_string(path)
        .map_err(|_| AddError::CannotRead(path.display().to_string()))?;
    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("")
        .to_string();
    if !valid_name(&name) {
        return Err(AddError::InvalidName(name));
    }
    let (_, counts) = FilterSet::parse(&text);
    std::fs::create_dir_all(dir).map_err(|_| AddError::CannotWrite(name.clone()))?;
    std::fs::write(dir.join(format!("{name}.txt")), text.as_bytes())
        .map_err(|_| AddError::CannotWrite(name.clone()))?;
    Ok((name, counts))
}

#[derive(Debug)]
pub enum RemoveError {
    Unknown,
    CannotRemove(String),
}

pub fn remove(name: &str) -> Result<(), RemoveError> {
    remove_from(&filters_dir(), name)
}

pub fn remove_from(dir: &Path, name: &str) -> Result<(), RemoveError> {
    if !valid_name(name) {
        return Err(RemoveError::Unknown);
    }
    let path = dir.join(format!("{name}.txt"));
    if !path.is_file() {
        return Err(RemoveError::Unknown);
    }
    std::fs::remove_file(path).map_err(|_| RemoveError::CannotRemove(name.to_string()))
}

/// One remotely updatable list in the catalog: canonical source,
/// stable local stem. Only catalogued lists auto-update; user-added
/// lists (via `list-add`) are never fetched or replaced.
pub struct CatalogList {
    pub name: &'static str,
    pub title: &'static str,
    pub url: &'static str,
}

pub const CATALOG: &[CatalogList] = &[
    CatalogList {
        name: "easylist",
        title: "EasyList",
        url: "https://easylist.to/easylist/easylist.txt",
    },
    CatalogList {
        name: "easyprivacy",
        title: "EasyPrivacy",
        url: "https://easylist.to/easylist/easyprivacy.txt",
    },
];

pub fn catalog_entry(name: &str) -> Option<&'static CatalogList> {
    CATALOG.iter().find(|c| c.name == name)
}

/// Per-list update metadata, stored as `<name>.meta.json` beside the
/// list file (the loader only reads `*.txt`, so sidecars are inert).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListMeta {
    #[serde(default)]
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// Unix seconds of the last successful content install (0 = never).
    #[serde(default)]
    pub updated_at: u64,
    /// Unix seconds of the last update attempt (success or failure).
    #[serde(default)]
    pub last_checked: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Update cadence in days from the list's `! Expires:` header
    /// (0 = unset, callers fall back to [`DEFAULT_TTL_DAYS`]).
    #[serde(default)]
    pub ttl_days: u64,
    /// "ok" | "error: <reason>" ("" before the first attempt).
    #[serde(default)]
    pub status: String,
}

pub const DEFAULT_TTL_DAYS: u64 = 4;
/// Hard cap on one downloaded list body.
const MAX_LIST_BYTES: usize = 16 * 1024 * 1024;
/// Minimum plausible rule count for a real maintained list. Guards
/// against error pages / truncated downloads replacing a good list.
const MIN_LIST_RULES: usize = 500;
/// After a failed attempt, wait at least this long before retrying.
const RETRY_BACKOFF_SECS: u64 = 3600;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn meta_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.meta.json"))
}

pub fn load_meta_in(dir: &Path, name: &str) -> ListMeta {
    std::fs::read_to_string(meta_path(dir, name))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_meta_in(dir: &Path, name: &str, meta: &ListMeta) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = serde_json::to_string_pretty(meta)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = dir.join(format!("{name}.meta.json.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, meta_path(dir, name))
}

/// One installed list with its parse counts and update metadata.
pub struct ListInfo {
    pub name: String,
    pub title: String,
    pub counts: Result<RuleCounts, ()>,
    pub meta: ListMeta,
    /// Bundled starter list (`easylist-mini` / `easyprivacy-mini`).
    pub starter: bool,
    pub catalogued: bool,
}

pub fn infos() -> Vec<ListInfo> {
    infos_in(&filters_dir())
}

pub fn infos_in(dir: &Path) -> Vec<ListInfo> {
    summaries_in(dir)
        .into_iter()
        .map(|s| {
            let starter = s.name.ends_with("-mini");
            let catalog_name = if starter {
                s.name.strip_suffix("-mini").unwrap_or(&s.name)
            } else {
                &s.name
            };
            let entry = catalog_entry(catalog_name);
            let mut meta = load_meta_in(dir, &s.name);
            if meta.url.is_empty()
                && let Some(entry) = entry
            {
                meta.url = entry.url.to_string();
            }
            ListInfo {
                title: entry.map_or_else(|| s.name.clone(), |c| c.title.to_string()),
                name: s.name,
                counts: s.counts,
                meta,
                starter,
                catalogued: entry.is_some(),
            }
        })
        .collect()
}

pub fn due_names() -> Vec<String> {
    due_names_in(&filters_dir(), now_secs())
}

/// Catalogued lists that should be fetched now: full list missing
/// (starter-only installs), never installed, or older than its TTL —
/// subject to an hour of retry backoff after a failed attempt.
pub fn due_names_in(dir: &Path, now: u64) -> Vec<String> {
    let mut due = Vec::new();
    for entry in CATALOG {
        let meta = load_meta_in(dir, entry.name);
        let ttl = if meta.ttl_days == 0 {
            DEFAULT_TTL_DAYS
        } else {
            meta.ttl_days
        };
        let installed = dir.join(format!("{}.txt", entry.name)).is_file();
        let stale = !installed
            || meta.updated_at == 0
            || now.saturating_sub(meta.updated_at) > ttl * 86_400;
        let backoff_ok =
            meta.last_checked == 0 || now.saturating_sub(meta.last_checked) > RETRY_BACKOFF_SECS;
        if stale && backoff_ok {
            due.push(entry.name.to_string());
        }
    }
    due
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    Updated {
        rules: usize,
        version: Option<String>,
    },
    NotModified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateError {
    NotCatalogued(String),
    Network(String),
    Http(u16),
    TooLarge,
    Invalid(String),
    Io(String),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotCatalogued(name) => write!(f, "not a catalogued list: {name}"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::Http(code) => write!(f, "HTTP {code}"),
            Self::TooLarge => write!(f, "list exceeds size limit"),
            Self::Invalid(msg) => write!(f, "invalid list: {msg}"),
            Self::Io(msg) => write!(f, "filesystem error: {msg}"),
        }
    }
}

struct Fetched {
    status: u16,
    etag: Option<String>,
    last_modified: Option<String>,
    body: Vec<u8>,
}

/// One conditional GET. TLS verification is ureq/rustls defaults —
/// never disabled. Non-2xx statuses are returned, not raised, so
/// 304 handling stays explicit.
fn fetch_list(
    url: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> Result<Fetched, UpdateError> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .http_status_as_error(false)
        .max_redirects(10)
        .build()
        .new_agent();
    let mut req = agent.get(url);
    if let Some(v) = etag {
        req = req.header("if-none-match", v);
    }
    if let Some(v) = last_modified {
        req = req.header("if-modified-since", v);
    }
    let mut res = req
        .call()
        .map_err(|e| UpdateError::Network(e.to_string()))?;
    let status = res.status().as_u16();
    let header = |name: &str| {
        res.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let etag_h = header("etag");
    let lm_h = header("last-modified");
    if status == 200
        && let Some(len) = header("content-length").and_then(|v| v.parse::<usize>().ok())
        && len > MAX_LIST_BYTES
    {
        return Err(UpdateError::TooLarge);
    }
    let body = if status == 200 {
        res.body_mut()
            .with_config()
            .limit(MAX_LIST_BYTES as u64)
            .read_to_vec()
            .map_err(|e| UpdateError::Network(e.to_string()))?
    } else {
        Vec::new()
    };
    Ok(Fetched {
        status,
        etag: etag_h,
        last_modified: lm_h,
        body,
    })
}

/// `! Version:` / `! Expires:` header values from the list head.
fn parse_list_header(text: &str) -> (Option<String>, u64) {
    let mut version = None;
    let mut ttl_days = 0u64;
    for line in text.lines().take(40) {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("! Version:") {
            version = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("! Expires:") {
            ttl_days = parse_expires_days(v);
        }
    }
    (version, ttl_days)
}

fn parse_expires_days(value: &str) -> u64 {
    let lower = value.to_ascii_lowercase();
    let num: String = lower
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let n: u64 = num.parse().unwrap_or(0);
    if n == 0 {
        return 0;
    }
    if lower.contains("hour") {
        (n / 24).max(1)
    } else {
        n
    }
}

/// Sanity-check a downloaded list before it may replace the installed
/// one: adblock header present and a plausible rule count. Returns
/// the hand-parser counts (for reporting) on success.
fn validate_list_text(text: &str) -> Result<(RuleCounts, Option<String>, u64), UpdateError> {
    let head: Option<&str> = text.lines().map(str::trim).find(|l| !l.is_empty());
    let has_title = text
        .lines()
        .take(40)
        .any(|l| l.trim_start().starts_with("! Title:"));
    let header_ok = head.is_some_and(|l| l.starts_with("[Adblock")) || has_title;
    if !header_ok {
        return Err(UpdateError::Invalid(
            "missing adblock header (not a filter list?)".to_string(),
        ));
    }
    let (_, counts) = FilterSet::parse(text);
    if counts.rules < MIN_LIST_RULES {
        return Err(UpdateError::Invalid(format!(
            "only {} rules parsed (expected at least {MIN_LIST_RULES})",
            counts.rules
        )));
    }
    let (version, ttl_days) = parse_list_header(text);
    Ok((counts, version, ttl_days))
}

fn record_failure(dir: &Path, name: &str, meta: &ListMeta, err: &UpdateError) {
    let mut failed = meta.clone();
    failed.last_checked = now_secs();
    failed.status = format!("error: {err}");
    let _ = save_meta_in(dir, name, &failed);
}

/// Fetch, validate, and atomically install the current upstream
/// version of one catalogued list. The previously installed file is
/// preserved (as `<name>.txt.bak`) and restored on install failure;
/// a failed update never leaves a partial list in place.
/// `url_override` exists for tests (local server) only.
pub fn update_list_in(
    dir: &Path,
    name: &str,
    url_override: Option<&str>,
) -> Result<UpdateOutcome, UpdateError> {
    let Some(entry) = catalog_entry(name) else {
        return Err(UpdateError::NotCatalogued(name.to_string()));
    };
    let url = url_override.unwrap_or(entry.url).to_string();
    let mut meta = load_meta_in(dir, name);
    meta.url = url.clone();
    let target = dir.join(format!("{name}.txt"));

    let fetched = match fetch_list(&url, meta.etag.as_deref(), meta.last_modified.as_deref()) {
        Ok(f) => f,
        Err(err) => {
            record_failure(dir, name, &meta, &err);
            return Err(err);
        }
    };

    if fetched.status == 304 && target.is_file() {
        meta.last_checked = now_secs();
        if meta.updated_at == 0 {
            meta.updated_at = meta.last_checked;
        }
        if meta.status.starts_with("error") {
            meta.status = "ok".to_string();
        }
        meta.etag = fetched.etag.or(meta.etag.take());
        meta.last_modified = fetched.last_modified.or(meta.last_modified.take());
        let _ = save_meta_in(dir, name, &meta);
        return Ok(UpdateOutcome::NotModified);
    }
    // A 304 with no installed file (meta outlived the list) falls
    // through to an unconditional refetch below via the 200 path:
    // treat any non-200/304-with-file as an HTTP error unless a
    // refetch succeeds.
    let fetched = if fetched.status == 304 {
        match fetch_list(&url, None, None) {
            Ok(f) => f,
            Err(e) => {
                record_failure(dir, name, &meta, &e);
                return Err(e);
            }
        }
    } else {
        fetched
    };
    if fetched.status != 200 {
        let err = UpdateError::Http(fetched.status);
        record_failure(dir, name, &meta, &err);
        return Err(err);
    }

    let text = match String::from_utf8(fetched.body) {
        Ok(t) => t,
        Err(_) => {
            let err = UpdateError::Invalid("body is not valid UTF-8".to_string());
            record_failure(dir, name, &meta, &err);
            return Err(err);
        }
    };
    let (counts, version, ttl_days) = match validate_list_text(&text) {
        Ok(v) => v,
        Err(e) => {
            record_failure(dir, name, &meta, &e);
            return Err(e);
        }
    };

    if let Err(e) = std::fs::create_dir_all(dir) {
        let err = UpdateError::Io(e.to_string());
        record_failure(dir, name, &meta, &err);
        return Err(err);
    }
    let backup = dir.join(format!("{name}.txt.bak"));
    let had_target = target.is_file();
    if had_target {
        let _ = std::fs::copy(&target, &backup);
    }
    let tmp = dir.join(format!("{name}.txt.tmp"));
    let install = std::fs::write(&tmp, text.as_bytes())
        .map_err(|e| UpdateError::Io(e.to_string()))
        .and_then(|()| std::fs::rename(&tmp, &target).map_err(|e| UpdateError::Io(e.to_string())));
    if let Err(err) = install {
        // Roll back to the previously valid list.
        if had_target {
            let _ = std::fs::copy(&backup, &target);
        }
        let _ = std::fs::remove_file(&tmp);
        record_failure(dir, name, &meta, &err);
        return Err(err);
    }

    // A pristine bundled starter is superseded by the full list;
    // a user-edited starter is left alone.
    let mini = dir.join(format!("{name}-mini.txt"));
    let bundled = match name {
        "easylist" => Some(BUNDLED_EASYLIST),
        "easyprivacy" => Some(BUNDLED_EASYPRIVACY),
        _ => None,
    };
    if let (Some(bundled), Ok(current)) = (bundled, std::fs::read_to_string(&mini))
        && current == bundled
    {
        let _ = std::fs::remove_file(&mini);
    }

    meta.etag = fetched.etag.or_else(|| meta.etag.take());
    meta.last_modified = fetched.last_modified.or_else(|| meta.last_modified.take());
    meta.version = version.clone();
    meta.ttl_days = ttl_days;
    meta.updated_at = now_secs();
    meta.last_checked = meta.updated_at;
    meta.status = "ok".to_string();
    let _ = save_meta_in(dir, name, &meta);
    Ok(UpdateOutcome::Updated {
        rules: counts.rules,
        version,
    })
}

/// Update each named catalogued list (production URLs).
pub type UpdateResults = Vec<(String, Result<UpdateOutcome, UpdateError>)>;

pub fn update_names(names: &[String]) -> UpdateResults {
    update_names_in(&filters_dir(), names, None)
}

pub fn update_names_in(dir: &Path, names: &[String], url_override: Option<&str>) -> UpdateResults {
    names
        .iter()
        .map(|name| (name.clone(), update_list_in(dir, name, url_override)))
        .collect()
}

/// Format a unix timestamp as `YYYY-MM-DD` (UTC) without a date crate.
pub fn fmt_date(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::{
        AddError, RemoveError, add_to, load_engine_in, remove_from, summaries_in, valid_name,
    };

    fn test_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rustbrave-lists-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn bundled_starter_lists_parse_clean_and_seed_once() {
        // Every bundled rule is in the supported subset: nothing skipped.
        for text in [super::BUNDLED_EASYLIST, super::BUNDLED_EASYPRIVACY] {
            let (_, counts) = crate::core::FilterSet::parse(text);
            assert_eq!(counts.skipped, 0);
            assert!(counts.rules >= 30, "rules={}", counts.rules);
        }
        // Seeding writes both files into a fresh dir, then never again.
        let dir = test_dir("seed").join("filters");
        super::seed_bundled_in(&dir);
        assert!(dir.join("easylist-mini.txt").is_file());
        assert!(dir.join("easyprivacy-mini.txt").is_file());
        std::fs::write(dir.join("easylist-mini.txt"), "user-edited").unwrap();
        super::seed_bundled_in(&dir);
        assert_eq!(
            std::fs::read_to_string(dir.join("easylist-mini.txt")).unwrap(),
            "user-edited"
        );
        // Seeded lists actually block a bundled tracker domain.
        let engine = load_engine_in(&dir);
        assert_eq!(
            crate::core::blocked_governed(
                "https://www.google-analytics.com/x",
                &engine,
                true,
                &[],
                None,
                "other"
            ),
            Ok(true)
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn engine_blocks_from_loaded_lists() {
        let dir = test_dir("engine").join("filters");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "||ads.example^\n").unwrap();
        let engine = load_engine_in(&dir);
        assert_eq!(
            crate::core::blocked_governed(
                "https://ads.example/x",
                &engine,
                true,
                &[],
                None,
                "other"
            ),
            Ok(true)
        );
        assert_eq!(
            crate::core::blocked_governed(
                "https://ok.example/x",
                &engine,
                true,
                &[],
                None,
                "other"
            ),
            Ok(false)
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn names_are_ascii_and_bounded() {
        assert!(valid_name("easylist"));
        assert!(valid_name("easy.list_2-test"));
        assert!(!valid_name(""));
        assert!(!valid_name("bad name"));
        assert!(!valid_name("lälista"));
        assert!(!valid_name(&"a".repeat(65)));
    }

    #[test]
    fn summaries_are_sorted_and_report_unreadable() {
        let dir = test_dir("summaries").join("filters");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("beta.txt"), "||b.example^\n").unwrap();
        std::fs::write(dir.join("alpha.txt"), "||a.example^\n\n||c.example^\n").unwrap();
        std::fs::write(dir.join("broken.txt"), [0xFFu8, 0xFE, 0x0A]).unwrap();
        std::fs::write(dir.join("ignored.md"), "||d.example^\n").unwrap();
        std::fs::write(dir.join("bad name.txt"), "||e.example^\n").unwrap();

        let summaries = summaries_in(&dir);
        let names: Vec<&str> = summaries.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["alpha", "beta", "broken"]);
        assert_eq!(
            summaries[0].counts,
            Ok(super::RuleCounts {
                rules: 2,
                skipped: 0
            })
        );
        assert_eq!(summaries[2].counts, Err(()));

        let engine = load_engine_in(&dir);
        let blocked = |u: &str| crate::core::blocked_governed(u, &engine, true, &[], None, "other");
        assert_eq!(blocked("http://a.example/"), Ok(true));
        assert_eq!(blocked("http://b.example/"), Ok(true));
        assert_eq!(blocked("http://c.example/"), Ok(true));
        assert_eq!(blocked("http://d.example/"), Ok(false));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn add_copies_list_and_counts_rules() {
        let root = test_dir("add");
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("easy.txt");
        std::fs::write(
            &source,
            "! comment\n||added.example^\n||opt.example^$third-party\n",
        )
        .unwrap();
        let dir = root.join("filters");

        let (name, counts) = add_to(&dir, &source).unwrap();
        assert_eq!(name, "easy");
        assert_eq!(
            counts,
            super::RuleCounts {
                rules: 1,
                skipped: 1
            }
        );
        assert!(dir.join("easy.txt").is_file());
        assert_eq!(
            crate::core::blocked_governed(
                "http://added.example/",
                &load_engine_in(&dir),
                true,
                &[],
                None,
                "other"
            ),
            Ok(true)
        );

        std::fs::write(&source, "||second.example^\n").unwrap();
        let (_, counts) = add_to(&dir, &source).unwrap();
        assert_eq!(
            counts,
            super::RuleCounts {
                rules: 1,
                skipped: 0
            }
        );
        assert_eq!(
            crate::core::blocked_governed(
                "http://second.example/",
                &load_engine_in(&dir),
                true,
                &[],
                None,
                "other"
            ),
            Ok(true)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn add_reports_missing_read_and_bad_name() {
        let root = test_dir("add-errors");
        std::fs::create_dir_all(&root).unwrap();
        let dir = root.join("filters");

        let missing = add_to(&dir, &root.join("nope.txt")).unwrap_err();
        assert!(matches!(missing, AddError::CannotRead(_)));

        let bad = root.join("bad name.txt");
        std::fs::write(&bad, "||x.example^\n").unwrap();
        let error = add_to(&dir, &bad).unwrap_err();
        match error {
            AddError::InvalidName(name) => assert_eq!(name, "bad name"),
            other => panic!("unexpected error: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_deletes_known_list_only() {
        let root = test_dir("remove");
        let dir = root.join("filters");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("foo.txt"), "||x.example^\n").unwrap();

        assert!(matches!(
            remove_from(&dir, "nope"),
            Err(RemoveError::Unknown)
        ));
        assert!(matches!(
            remove_from(&dir, "bad name"),
            Err(RemoveError::Unknown)
        ));
        remove_from(&dir, "foo").unwrap();
        assert!(!dir.join("foo.txt").exists());
        assert!(matches!(
            remove_from(&dir, "foo"),
            Err(RemoveError::Unknown)
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn big_list(rules: usize) -> Vec<u8> {
        let mut text = String::from(
            "[Adblock Plus 2.0]\n! Version: 209901010000\n! Title: EasyList\n! Expires: 4 days\n",
        );
        for i in 0..rules {
            text.push_str(&format!("||ad{i}.example^\n"));
        }
        text.into_bytes()
    }

    /// One-shot HTTP server: serves scripted responses in order and
    /// records raw request heads for assertions.
    type ScriptedResponse = (u16, Vec<(String, String)>, Vec<u8>);

    fn list_server(
        responses: Vec<ScriptedResponse>,
    ) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_thread = std::sync::Arc::clone(&seen);
        let queue = std::sync::Arc::new(std::sync::Mutex::new(
            responses
                .into_iter()
                .collect::<std::collections::VecDeque<_>>(),
        ));
        std::thread::spawn(move || {
            // NOTE: bind the count first — a guard temporary in the
            // range expression would live for the whole loop and
            // deadlock the pop_front lock below.
            let count = queue.lock().unwrap().len();
            for _ in 0..count {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && head.len() < 65536 {
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    head.push(byte[0]);
                }
                seen_thread
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&head).into_owned());
                let (status, headers, body) = queue.lock().unwrap().pop_front().unwrap();
                let mut response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    response.push_str(&format!("{k}: {v}\r\n"));
                }
                response.push_str("\r\n");
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        (port, seen)
    }

    fn etag_header(v: &str) -> Vec<(String, String)> {
        vec![("ETag".to_string(), v.to_string())]
    }

    #[test]
    fn update_installs_full_list_and_removes_pristine_starter() {
        let root = test_dir("update-ok");
        let dir = root.join("filters");
        super::seed_bundled_in(&dir);
        assert!(dir.join("easylist-mini.txt").is_file());
        let body = big_list(600);
        let (port, _seen) = list_server(vec![(200, etag_header("\"v1\""), body.clone())]);
        let url = format!("http://127.0.0.1:{port}/easylist.txt");
        let outcome = super::update_list_in(&dir, "easylist", Some(&url)).unwrap();
        assert_eq!(
            outcome,
            super::UpdateOutcome::Updated {
                rules: 600,
                version: Some("209901010000".to_string())
            }
        );
        assert_eq!(std::fs::read(dir.join("easylist.txt")).unwrap(), body);
        assert!(!dir.join("easylist-mini.txt").exists());
        let meta = super::load_meta_in(&dir, "easylist");
        assert_eq!(meta.etag.as_deref(), Some("\"v1\""));
        assert_eq!(meta.status, "ok");
        assert!(meta.updated_at > 0);
        assert_eq!(meta.ttl_days, 4);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_304_sends_conditional_and_keeps_file() {
        let root = test_dir("update-304");
        let dir = root.join("filters");
        std::fs::create_dir_all(&dir).unwrap();
        let body = big_list(600);
        let (port, seen) = list_server(vec![
            (200, etag_header("\"v1\""), body.clone()),
            (304, etag_header("\"v1\""), Vec::new()),
        ]);
        let url = format!("http://127.0.0.1:{port}/easylist.txt");
        super::update_list_in(&dir, "easylist", Some(&url)).unwrap();
        let outcome = super::update_list_in(&dir, "easylist", Some(&url)).unwrap();
        assert_eq!(outcome, super::UpdateOutcome::NotModified);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let heads = seen.lock().unwrap();
        assert_eq!(heads.len(), 2);
        assert!(
            heads[1]
                .to_ascii_lowercase()
                .contains("if-none-match: \"v1\""),
            "{}",
            heads[1]
        );
        drop(heads);
        assert_eq!(std::fs::read(dir.join("easylist.txt")).unwrap(), body);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_rejects_invalid_list_and_preserves_previous() {
        let root = test_dir("update-invalid");
        let dir = root.join("filters");
        std::fs::create_dir_all(&dir).unwrap();
        let good = big_list(600);
        let (port, _s1) = list_server(vec![(200, etag_header("\"v1\""), good.clone())]);
        let url = format!("http://127.0.0.1:{port}/easylist.txt");
        super::update_list_in(&dir, "easylist", Some(&url)).unwrap();

        let garbage = b"<html><body>not a filter list</body></html>".to_vec();
        let (port2, _s2) = list_server(vec![(200, etag_header("\"v2\""), garbage)]);
        let url2 = format!("http://127.0.0.1:{port2}/easylist.txt");
        let err = super::update_list_in(&dir, "easylist", Some(&url2)).unwrap_err();
        assert!(matches!(err, super::UpdateError::Invalid(_)), "{err:?}");
        assert_eq!(std::fs::read(dir.join("easylist.txt")).unwrap(), good);
        let meta = super::load_meta_in(&dir, "easylist");
        assert!(meta.status.starts_with("error:"), "{}", meta.status);
        assert_eq!(meta.etag.as_deref(), Some("\"v1\""), "old etag kept");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_http_error_preserves_installed_list() {
        let root = test_dir("update-500");
        let dir = root.join("filters");
        std::fs::create_dir_all(&dir).unwrap();
        let good = big_list(600);
        let (port, _s1) = list_server(vec![(200, vec![], good.clone())]);
        let url = format!("http://127.0.0.1:{port}/easylist.txt");
        super::update_list_in(&dir, "easylist", Some(&url)).unwrap();
        let (port2, _s2) = list_server(vec![(500, vec![], b"boom".to_vec())]);
        let url2 = format!("http://127.0.0.1:{port2}/easylist.txt");
        let err = super::update_list_in(&dir, "easylist", Some(&url2)).unwrap_err();
        assert_eq!(err, super::UpdateError::Http(500));
        assert_eq!(std::fs::read(dir.join("easylist.txt")).unwrap(), good);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn seed_restores_deleted_starter_only_without_full_list() {
        let root = test_dir("seed-restore");
        let dir = root.join("filters");
        super::seed_bundled_in(&dir);
        std::fs::remove_file(dir.join("easylist-mini.txt")).unwrap();
        super::seed_bundled_in(&dir);
        assert!(
            dir.join("easylist-mini.txt").is_file(),
            "deleted starter restored"
        );
        std::fs::write(dir.join("easylist.txt"), "||full.example^\n").unwrap();
        std::fs::remove_file(dir.join("easylist-mini.txt")).unwrap();
        super::seed_bundled_in(&dir);
        assert!(
            !dir.join("easylist-mini.txt").exists(),
            "no resurrection beside the full list"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn due_names_cover_fresh_and_stale_with_backoff() {
        let root = test_dir("due");
        let dir = root.join("filters");
        std::fs::create_dir_all(&dir).unwrap();
        let now = 2_000_000_000u64;
        // Fresh install: both catalogued lists due.
        assert_eq!(
            super::due_names_in(&dir, now),
            vec!["easylist".to_string(), "easyprivacy".to_string()]
        );
        // Recently checked (failed) → backoff suppresses easyprivacy.
        let mut meta = super::load_meta_in(&dir, "easyprivacy");
        meta.updated_at = now - 10 * 86_400;
        meta.last_checked = now - 60;
        meta.ttl_days = 4;
        super::save_meta_in(&dir, "easyprivacy", &meta).unwrap();
        std::fs::write(dir.join("easyprivacy.txt"), "x").unwrap();
        // Stale content, old check → easylist due.
        let mut meta = super::load_meta_in(&dir, "easylist");
        meta.updated_at = now - 10 * 86_400;
        meta.last_checked = now - 7200;
        meta.ttl_days = 4;
        super::save_meta_in(&dir, "easylist", &meta).unwrap();
        std::fs::write(dir.join("easylist.txt"), "x").unwrap();
        assert_eq!(super::due_names_in(&dir, now), vec!["easylist".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fmt_date_matches_known_values() {
        assert_eq!(super::fmt_date(0), "1970-01-01");
        assert_eq!(super::fmt_date(1_704_067_200), "2024-01-01");
        assert_eq!(super::fmt_date(1_735_689_600), "2025-01-01");
    }
}
