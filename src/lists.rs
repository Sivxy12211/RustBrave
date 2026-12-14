//! Filter lists stored as text files under `<data dir>/filters`.
//!
//! The directory is the enable/disable switch: every valid `*.txt` file in
//! it is one enabled list, read in ASCII name order.

use std::path::{Path, PathBuf};

use crate::core::{FilterSet, RuleCounts};
use crate::store::data_dir;

pub fn filters_dir() -> PathBuf {
    data_dir().join("filters")
}

const BUNDLED_EASYLIST: &str = include_str!("../assets/filters/easylist-mini.txt");
const BUNDLED_EASYPRIVACY: &str = include_str!("../assets/filters/easyprivacy-mini.txt");

/// First GUI run only: when the filters directory does not exist yet,
/// write the bundled starter lists into it. Never called by CLI paths
/// (the `lists`/`blocked` sandbox cases stay pure). Best-effort:
/// failures are silent, matching `load_all`'s tolerance.
pub fn seed_bundled() {
    seed_bundled_in(&filters_dir());
}

fn seed_bundled_in(dir: &Path) {
    if dir.exists() {
        return;
    }
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let _ = std::fs::write(dir.join("easylist-mini.txt"), BUNDLED_EASYLIST);
    let _ = std::fs::write(dir.join("easyprivacy-mini.txt"), BUNDLED_EASYPRIVACY);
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
}
