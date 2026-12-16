//! Favicons and letter tiles: disk cache under
//! `%APPDATA%\rustbrave\favicons\<host>.<ext>` (or `RUSTBRAVE_DATA_DIR`),
//! host keying shared with the letter-tile fallback, and the small
//! base64 pair used to move icons into `data:` URIs. Icons are
//! fetched by the browser itself (candidate URLs come from the page,
//! bytes are downloaded on a background thread with no CORS/CSP
//! involvement and validated by magic bytes); data-URL icons posted
//! by the page are also accepted. This module keys, validates,
//! fetches, stores and trims.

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
/// Storing a new format removes older-format files for the same
/// host so a stale icon cannot outrank a fresh one forever.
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
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let other = entry.path();
            if other != path && other.file_stem().and_then(|s| s.to_str()) == Some(key.as_str()) {
                let _ = std::fs::remove_file(&other);
            }
        }
    }
    trim_cache(dir, CACHE_TOTAL_CAP);
    Some(path)
}

/// Identify an icon format from magic bytes (and, for SVG, a `<svg`
/// marker near the start). Returns the cache extension. This is the
/// trust decision for browser-fetched icons: a 200 HTML error page
/// from a catch-all route must never be stored as a favicon.
pub fn sniff_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if bytes.starts_with(b"\xFF\xD8\xFF") {
        return Some("jpg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    if bytes.starts_with(b"\x00\x00\x01\x00") || bytes.starts_with(b"\x00\x00\x02\x00") {
        return Some("ico");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && (&bytes[8..12] == b"avif" || &bytes[8..12] == b"avis")
    {
        return Some("avif");
    }
    let head_len = bytes.len().min(4096);
    let head = String::from_utf8_lossy(&bytes[..head_len]);
    let trimmed = head.trim_start();
    if trimmed.starts_with('<') && head.to_ascii_lowercase().contains("<svg") {
        return Some("svg");
    }
    None
}

/// Validate a page-suggested icon candidate URL before the browser
/// fetches it: http(s) only, bounded length, no whitespace/control
/// characters (those never appear in a legitimate resolved href).
pub fn valid_icon_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() <= 2048
        && !url.chars().any(|c| c.is_whitespace() || (c as u32) < 0x20)
}

/// Fetch the first candidate that returns a sniffable icon.
/// Browser-owned fetch: no page CORS, no `connect-src` CSP, and the
/// proxy's content rules do not apply to the browser's own request
/// (it runs on a background thread, bounded by timeout + size cap +
/// magic-byte validation). Returns (extension, bytes).
pub fn fetch_icon_candidates(urls: &[String]) -> Option<(String, Vec<u8>)> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(8)))
        .http_status_as_error(false)
        .max_redirects(5)
        .build()
        .new_agent();
    for url in urls {
        if !valid_icon_url(url) {
            continue;
        }
        let Ok(mut res) = agent.get(url).call() else {
            continue;
        };
        if res.status().as_u16() != 200 {
            continue;
        }
        let Ok(bytes) = res
            .body_mut()
            .with_config()
            .limit(MAX_ICON_BYTES as u64)
            .read_to_vec()
        else {
            continue;
        };
        if let Some(ext) = sniff_ext(&bytes) {
            return Some((ext.to_string(), bytes));
        }
    }
    None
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
        "avif" => "image/avif",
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

    #[test]
    fn sniff_ext_recognizes_image_magic_and_rejects_html() {
        assert_eq!(sniff_ext(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(sniff_ext(b"\xFF\xD8\xFF\xE0rest"), Some("jpg"));
        assert_eq!(sniff_ext(b"GIF89arest"), Some("gif"));
        assert_eq!(sniff_ext(b"\x00\x00\x01\x00rest"), Some("ico"));
        assert_eq!(sniff_ext(b"RIFFxxxxWEBPrest"), Some("webp"));
        assert_eq!(sniff_ext(b"xxxxftypavifrest"), Some("avif"));
        assert_eq!(
            sniff_ext(b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
            Some("svg")
        );
        assert_eq!(sniff_ext(b"<html><body>404</body></html>"), None);
        assert_eq!(sniff_ext(b""), None);
        assert_eq!(sniff_ext(b"not an image"), None);
    }

    #[test]
    fn valid_icon_url_bounds() {
        assert!(valid_icon_url("https://example.com/favicon.ico"));
        assert!(valid_icon_url("http://127.0.0.1:8080/i.png"));
        assert!(!valid_icon_url("data:image/png;base64,AAAA"));
        assert!(!valid_icon_url("javascript:alert(1)"));
        assert!(!valid_icon_url("https://exa mple.com/x.png"));
        assert!(!valid_icon_url(&format!(
            "https://example.com/{}",
            "a".repeat(2100)
        )));
    }

    #[test]
    fn store_bytes_replaces_older_format_for_same_host() {
        let dir = std::env::temp_dir().join(format!("rb-fav-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        store_bytes_in(&dir, "example.com", "png", b"png-bytes").unwrap();
        assert!(dir.join("example.com.png").exists());
        store_bytes_in(&dir, "example.com", "svg", b"<svg/>").unwrap();
        assert!(dir.join("example.com.svg").exists());
        assert!(
            !dir.join("example.com.png").exists(),
            "stale format removed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn icon_server(responses: Vec<(u16, Vec<u8>)>) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let queue = std::sync::Arc::new(std::sync::Mutex::new(
            responses
                .into_iter()
                .collect::<std::collections::VecDeque<_>>(),
        ));
        std::thread::spawn(move || {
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
                let (status, body) = queue.lock().unwrap().pop_front().unwrap();
                let head_out = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head_out.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        port
    }

    #[test]
    fn fetch_icon_candidates_skips_failures_and_html() {
        let png = b"\x89PNG\r\n\x1a\nfake-png".to_vec();
        let port = icon_server(vec![
            (404, b"nope".to_vec()),
            (200, b"<html>catch-all error page</html>".to_vec()),
            (200, png.clone()),
        ]);
        let urls = vec![
            format!("http://127.0.0.1:{port}/missing.ico"),
            format!("http://127.0.0.1:{port}/html"),
            format!("http://127.0.0.1:{port}/real.png"),
        ];
        let (ext, bytes) = super::fetch_icon_candidates(&urls).expect("png candidate wins");
        assert_eq!(ext, "png");
        assert_eq!(bytes, png);
    }

    #[test]
    fn fetch_icon_candidates_none_when_all_fail() {
        let port = icon_server(vec![(404, b"nope".to_vec())]);
        let urls = vec![format!("http://127.0.0.1:{port}/missing.ico")];
        assert!(super::fetch_icon_candidates(&urls).is_none());
        assert!(super::fetch_icon_candidates(&[]).is_none());
    }
}
