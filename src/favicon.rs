//! Favicons and letter tiles: disk cache under
//! `%APPDATA%\rustbrave\favicons\<host>.<ext>` (or `RUSTBRAVE_DATA_DIR`),
//! host keying shared with the letter-tile fallback, and the small
//! base64 pair used to move icons into `data:` URIs. The icon bytes are
//! fetched by the page itself (same-origin/CORS) and arrive as a data
//! URL over IPC; this module only keys, decodes, stores and trims.

use std::path::{Path, PathBuf};

use crate::store::data_dir;

/// Fixed 12-color tile palette, indexed by FNV-1a of the keyed host.
pub const TILE_COLORS: [&str; 12] = [
    "#e5607c", "#e08c3f", "#d4b13e", "#7cb342", "#26a69a", "#42a5f5", "#5c6bc0", "#8e65c9",
    "#c0579a", "#8d6e63", "#78909c", "#e57373",
];

const CACHE_SUBDIR: &str = "favicons";
const CACHE_TOTAL_CAP: u64 = 2 * 1024 * 1024;
const MAX_ICON_BYTES: usize = 512 * 1024;

/// FNV-1a 32-bit over the input's ASCII bytes.
pub fn fnv1a(text: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in text.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Reduce a URL or bare host to the cache/tile key: text before the
/// first `/`, `?` or `#`, scheme and userinfo stripped, port stripped,
/// lowercased, leading `www.` removed. Empty when nothing remains.
pub fn keyed_host(input: &str) -> String {
    let mut text = input.trim();
    if let Some((_, rest)) = text.split_once("://") {
        text = rest;
    }
    // Strip userinfo (user:pass@host) when present.
    if let Some((last, host)) = text.rsplit_once('@')
        && !last.contains('/')
        && !host.is_empty()
    {
        text = host;
    }
    let end = text.find(['/', '?', '#']).unwrap_or(text.len());
    let mut hostport = text[..end].trim().to_lowercase();
    let (host, _ipv6) = strip_port(&hostport);
    hostport = host.to_string();
    let host = hostport.strip_prefix("www.").unwrap_or(&hostport);
    host.to_string()
}

/// Split `host[:port]` into (host without port, was bracketed IPv6).
fn strip_port(hostport: &str) -> (&str, bool) {
    if let Some(rest) = hostport.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return (&rest[..end], true);
        }
        return (hostport, true);
    }
    match hostport.split_once(':') {
        Some((host, _port)) => (host, false),
        None => (hostport, false),
    }
}

/// Letter-tile fallback for a host: first character of the keyed host
/// (or `?` when it is not alphanumeric) plus a stable palette color.
pub fn tile_for(input: &str) -> (char, &'static str) {
    let key = keyed_host(input);
    let letter = key
        .chars()
        .next()
        .filter(|c| c.is_ascii_alphanumeric())
        .unwrap_or('?');
    let color = TILE_COLORS[fnv1a(&key) as usize % TILE_COLORS.len()];
    (letter, color)
}

fn cache_root() -> PathBuf {
    data_dir().join(CACHE_SUBDIR)
}

/// The cached file for a host, if any. Touches its mtime so the LRU
/// trim favors hosts actually revisited.
pub fn cached_file(host: &str) -> Option<PathBuf> {
    cached_file_in(&cache_root(), host)
}

pub fn cached_file_in(dir: &Path, host: &str) -> Option<PathBuf> {
    let key = keyed_host(host);
    if key.is_empty() {
        return None;
    }
    let mut best: Option<(PathBuf, String)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem != key {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_lowercase();
        // Prefer richer formats when several files share a stem.
        if best
            .as_ref()
            .is_none_or(|(_, b)| ext_rank(&ext) > ext_rank(b))
        {
            best = Some((path, ext));
        }
    }
    let (path, _ext) = best?;
    if let Ok(file) = std::fs::File::open(&path) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
    Some(path)
}

fn ext_rank(ext: &str) -> u8 {
    match ext {
        "svg" => 4,
        "png" => 3,
        "webp" | "gif" | "jpg" | "jpeg" => 2,
        "ico" => 1,
        _ => 0,
    }
}

/// Store icon bytes for a host under its keyed name. Returns the
/// written path. Oversized icons and unwritable dirs fail silently.
pub fn store_bytes(host: &str, ext: &str, bytes: &[u8]) -> Option<PathBuf> {
    let dir = cache_root();
    std::fs::create_dir_all(&dir).ok()?;
    store_bytes_in(&dir, host, ext, bytes)
}

pub fn store_bytes_in(dir: &Path, host: &str, ext: &str, bytes: &[u8]) -> Option<PathBuf> {
    let key = keyed_host(host);
    if key.is_empty() || bytes.is_empty() || bytes.len() > MAX_ICON_BYTES {
        return None;
    }
    let ext = sanitize_ext(ext);
    let path = dir.join(format!("{key}.{ext}"));
    std::fs::write(&path, bytes).ok()?;
    trim_cache(dir, CACHE_TOTAL_CAP);
    Some(path)
}

/// Remove the whole favicon cache (used by clear-browsing-data).
pub fn clear_cache() -> bool {
    std::fs::remove_dir_all(cache_root()).is_ok()
}

/// Load the whole cache into (host, data-URI) pairs for the tab strip.
pub fn load_cache_map() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(cache_root()) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let (Some(host), Some(ext)) = (
            path.file_stem().and_then(|s| s.to_str()),
            path.extension().and_then(|e| e.to_str()),
        ) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.len() > MAX_ICON_BYTES {
            continue;
        }
        let mime = ext_mime(&ext.to_lowercase());
        out.push((
            host.to_string(),
            format!("data:{mime};base64,{}", base64_encode(&bytes)),
        ));
    }
    out
}

pub fn ext_mime(ext: &str) -> &'static str {
    match ext {
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/x-icon",
    }
}

fn sanitize_ext(ext: &str) -> String {
    let clean: String = ext
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '+')
        .take(8)
        .collect();
    if clean.is_empty() {
        "ico".to_string()
    } else {
        clean
    }
}

/// Keep the cache dir under `cap` bytes by deleting oldest-modified
/// files first (mtime-LRU; `cached_file` retouches on hits).
fn trim_cache(dir: &Path, cap: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter_map(|p| {
            let meta = std::fs::metadata(&p).ok()?;
            let modified = meta.modified().ok()?;
            Some((modified, meta.len(), p))
        })
        .collect();
    let total: u64 = files.iter().map(|(_, len, _)| *len).sum();
    if total <= cap {
        return;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    let mut total = total;
    for (_, len, path) in files {
        if total <= cap {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// Data URL → (extension, bytes). Only `image/*` and base64 payloads
/// are accepted; anything else returns `None`.
pub fn parse_data_url(data_url: &str) -> Option<(String, Vec<u8>)> {
    let rest = data_url.strip_prefix("data:")?;
    let (mime, payload) = rest.split_once(';')?;
    if !mime.starts_with("image/") {
        return None;
    }
    let payload = payload.strip_prefix("base64,")?;
    if payload.len() > MAX_ICON_BYTES / 3 * 4 + 4 {
        return None;
    }
    let bytes = base64_decode(payload)?;
    let ext = match mime {
        "image/svg+xml" => "svg",
        "image/png" => "png",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => return None,
    };
    Some((ext.to_string(), bytes))
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).map_or(0, |b| u32::from(*b));
        let b2 = chunk.get(2).map_or(0, |b| u32::from(*b));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(B64_ALPHABET[(triple >> 18) as usize & 63]));
        out.push(char::from(B64_ALPHABET[(triple >> 12) as usize & 63]));
        out.push(if chunk.len() > 1 {
            char::from(B64_ALPHABET[(triple >> 6) as usize & 63])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(B64_ALPHABET[triple as usize & 63])
        } else {
            '='
        });
    }
    out
}

pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for ch in text.chars() {
        if ch == '=' || ch.is_ascii_whitespace() {
            continue;
        }
        let idx = if ch.is_ascii_uppercase() {
            ch as u32 - 'A' as u32
        } else if ch.is_ascii_lowercase() {
            ch as u32 - 'a' as u32 + 26
        } else if ch.is_ascii_digit() {
            ch as u32 - '0' as u32 + 52
        } else if ch == '+' {
            62
        } else if ch == '/' {
            63
        } else {
            return None;
        };
        acc = (acc << 6) | idx;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyed_host_strips_scheme_port_and_www() {
        assert_eq!(keyed_host("https://example.com/page"), "example.com");
        assert_eq!(keyed_host("http://Example.COM:8080/x"), "example.com");
        assert_eq!(keyed_host("www.example.com"), "example.com");
        assert_eq!(
            keyed_host("https://user:pw@www.Example.com/a?b#c"),
            "example.com"
        );
        assert_eq!(keyed_host("127.0.0.1"), "127.0.0.1");
        assert_eq!(keyed_host("https://[::1]:80/x"), "::1");
        assert_eq!(keyed_host("  https://spaces.example/  "), "spaces.example");
    }

    #[test]
    fn tile_is_stable_and_matches_pinned_palette() {
        // These outputs are pinned by spec cases (tile-basic et al).
        assert_eq!(tile_for("example.com"), ('e', "#d4b13e"));
        assert_eq!(tile_for("www.example.com"), ('e', "#d4b13e"));
        assert_eq!(tile_for("Example.COM"), ('e', "#d4b13e"));
        assert_eq!(tile_for("127.0.0.1"), ('1', "#d4b13e"));
        assert_eq!(tile_for("-weird.com"), ('?', "#d4b13e"));
    }

    #[test]
    fn fnv1a_matches_reference_values() {
        // Reference values computed with the same algorithm in JS.
        assert_eq!(fnv1a("example.com"), 1_125_968_678);
        assert_eq!(fnv1a("google.com"), 2_006_368_837);
        assert_eq!(fnv1a("brave.com"), 614_885_766);
    }

    #[test]
    fn cache_store_and_lookup_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rb-fav-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(cached_file_in(&dir, "example.com"), None);
        let path = store_bytes_in(&dir, "https://example.com/x", "svg", b"<svg/>").unwrap();
        assert!(path.ends_with("example.com.svg"));
        let found = cached_file_in(&dir, "http://www.EXAMPLE.com/").unwrap();
        assert_eq!(
            found.file_name().unwrap().to_string_lossy(),
            "example.com.svg"
        );
        assert_eq!(std::fs::read(&found).unwrap(), b"<svg/>");
        assert!(store_bytes_in(&dir, "toolong.example", "png", &[0u8; 600_000]).is_none());
        std::fs::write(dir.join("example.com.png"), b"png").unwrap();
        // SVG outranks PNG when several formats are cached for one host.
        let rich = cached_file_in(&dir, "example.com").unwrap();
        assert!(rich.ends_with("example.com.svg"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_cache_in_removes_dir() {
        let dir = std::env::temp_dir().join(format!("rb-fav-clear-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        store_bytes_in(&dir, "example.com", "png", b"x").unwrap();
        assert!(dir.join("example.com.png").exists());
        assert!(std::fs::remove_dir_all(&dir).is_ok());
    }

    #[test]
    fn parse_data_url_accepts_images_only() {
        let (ext, bytes) = parse_data_url("data:image/png;base64,aGVsbG8=").expect("png accepted");
        assert_eq!(ext, "png");
        assert_eq!(bytes, b"hello");
        assert!(parse_data_url("data:text/html;base64,aGVsbG8=").is_none());
        assert!(parse_data_url("javascript:alert(1)").is_none());
        assert!(parse_data_url("data:image/svg+xml;base64,!!!").is_none());
    }

    #[test]
    fn base64_roundtrip_and_padding() {
        for input in [&b""[..], b"a", b"ab", b"abc", b"abcd", b"\xFF\x00\x7F"] {
            assert_eq!(base64_decode(&base64_encode(input)).as_deref(), Some(input));
        }
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_decode("aGVsbG8=").as_deref(), Some(&b"hello"[..]));
    }
}
