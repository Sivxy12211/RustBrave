//! Local HTTP/CONNECT filtering proxy for subresource blocking.
//!
//! WebView2 is pointed here with `ProxyConfig::Http`. When native
//! `WebResourceRequested` interception is active (the normal case on
//! Windows), the native layer decides with the full URL, resource type
//! and tab origin; the proxy then only forwards and tunnels. This is
//! deliberate: a host-only CONNECT decision cannot see a path
//! exception that the native layer already allowed, so double-deciding
//! made the browser contradict itself.
//!
//! When native interception is unavailable, the proxy is the fallback:
//! it matches plain HTTP on the absolute URL and HTTPS on the CONNECT
//! host, and answers blocked requests with an empty `403 Forbidden`.
//! Everything else is forwarded or tunneled with std only.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::core;

const MAX_HEAD: usize = 64 * 1024;
/// Concurrent worker connections. A loaded page keeps a handful per
/// host; 256 leaves generous headroom while stopping a local process
/// from exhausting threads/file handles through this proxy.
const MAX_CONNECTIONS: usize = 256;
/// A tunnel with no bytes in either direction for this long is dropped.
/// Streams that legitimately idle longer (SSE) reconnect at the app
/// layer; keeping sockets forever is the worse failure.
const TUNNEL_IDLE: Duration = Duration::from_secs(1800);
/// Idle bound for a plain HTTP response body.
const HTTP_IDLE: Duration = Duration::from_secs(300);
/// A peer that stops reading must not pin a writer forever.
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

const FORBIDDEN: &[u8] =
    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const BAD_REQUEST: &[u8] =
    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const BAD_GATEWAY: &[u8] =
    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const OVERLOADED: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

static LIVE_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

/// Decrements the live-connection count when a worker ends, including
/// on panic paths.
struct ConnectionGuard;

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        LIVE_CONNECTIONS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// One verified filtering event: a real decision this browser made
/// and enforced (a request answered 403 / refused, a YouTube
/// `adPlacements` field actually deleted by the page script). Every
/// number the Shields UI shows is derived from these events plus the
/// counters below — nothing is inferred from page-visible failures.
/// How far a verified block can honestly be attributed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockScope {
    /// The initiating tab is known (per-tab WebView2 interception,
    /// navigation refusal, page-script strip).
    Tab,
    /// The page origin is known but not the tab (HTTP proxy requests
    /// attributed by Referer).
    Page,
    /// No tab and no page: profile-wide worker requests, or a CONNECT
    /// tunnel from the fallback proxy. These count toward the lifetime
    /// total only and must never be charged to the active page.
    Profile,
}

impl BlockScope {
    pub fn label(self) -> &'static str {
        match self {
            BlockScope::Tab => "tab",
            BlockScope::Page => "page",
            BlockScope::Profile => "profile",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockEvent {
    pub id: u64,
    /// Unix seconds when the decision was enforced.
    pub ts: u64,
    /// Tab that initiated the request, when known. Only `Tab` scope
    /// carries an id; proxy CONNECT tunnels and profile-wide worker
    /// events have `None` here.
    pub tab_id: Option<u64>,
    /// Explicit attribution scope. Derived counts and the Shields
    /// panel must respect this: `Profile` events are never shown as
    /// "this page".
    pub scope: BlockScope,
    /// Keyed host of the initiating page, or "" when unattributable.
    pub page_origin: String,
    /// Keyed host of the blocked destination.
    pub dest_host: String,
    /// Resource type ("script", "image", "other", "document", ...).
    pub resource_type: String,
    /// Why: bundled list / filter rule / YouTube strip.
    pub source: String,
    /// Enforcement point: "proxy-http" | "proxy-connect" |
    /// "navigation" | "webview2" | "page-script".
    pub via: &'static str,
    /// Category: "network" (counted in the lifetime total) or
    /// "youtube" (reported separately, never merged into network).
    pub category: &'static str,
}

/// Retained event history cap (oldest dropped).
const MAX_EVENTS: usize = 1000;

/// Live blocker state shared between the UI thread (toggles, totals
/// display, settings flush) and the proxy worker threads.
#[derive(Debug)]
pub struct BlockState {
    pub enabled: bool,
    pub shields_off: Vec<String>,
    /// Lifetime verified network blocks (seeded from settings).
    pub total: u64,
    /// Verified network blocks since this process started.
    pub session: u64,
    /// True once the profile-wide WebView2 interception handler is
    /// installed. The proxy then forwards instead of re-deciding, so a
    /// host-only CONNECT rule can never override a full-URL exception.
    pub native_interception: bool,
    /// Recent verified events, oldest first.
    pub events: VecDeque<BlockEvent>,
    pub next_event_id: u64,
}

pub type SharedBlock = Arc<Mutex<BlockState>>;

pub fn new_shared(enabled: bool, shields_off: Vec<String>, total: u64) -> SharedBlock {
    Arc::new(Mutex::new(BlockState {
        enabled,
        shields_off,
        total,
        session: 0,
        native_interception: false,
        events: VecDeque::new(),
        next_event_id: 1,
    }))
}

fn lock_state(shared: &SharedBlock) -> std::sync::MutexGuard<'_, BlockState> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Called by the WebView2 module after the profile-wide handler is
/// registered. From then on the proxy must not decide again: the native
/// layer sees the full URL and per-tab origin, and a second host-only
/// decision can only contradict it.
pub fn set_native_active(shared: &SharedBlock) {
    lock_state(shared).native_interception = true;
}

fn native_active(shared: &SharedBlock) -> bool {
    lock_state(shared).native_interception
}

/// Snapshot the switches, then run the shields-governed decision.
fn governed(
    shared: &SharedBlock,
    engine: &core::SharedEngine,
    url: &str,
    origin_url: Option<&str>,
    resource_type: &str,
) -> Result<Option<core::BlockSource>, ()> {
    let (enabled, shields_off) = {
        let state = lock_state(shared);
        (state.enabled, state.shields_off.clone())
    };
    let eng = core::lock_engine(engine);
    core::decide_blocked(url, &eng, enabled, &shields_off, origin_url, resource_type)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn debug_block_logging() -> bool {
    static DEBUG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEBUG.get_or_init(|| std::env::var_os("RUSTBRAVE_DEBUG").is_some())
}

/// Record one verified filtering event. Network-category events also
/// increment the lifetime/session totals; other categories (YouTube
/// page-script strips) are retained for display but never merged
/// into the network total.
#[allow(clippy::too_many_arguments)]
pub fn record_block(
    shared: &SharedBlock,
    tab_id: Option<u64>,
    scope: BlockScope,
    page_origin: &str,
    dest_host: &str,
    resource_type: &str,
    source: &str,
    via: &'static str,
    category: &'static str,
) {
    debug_assert!(
        match scope {
            BlockScope::Tab => tab_id.is_some(),
            BlockScope::Page => !page_origin.is_empty(),
            BlockScope::Profile => tab_id.is_none() && page_origin.is_empty(),
        },
        "block scope {scope:?} does not match its attribution (tab={tab_id:?}, origin={page_origin:?})"
    );
    let mut state = lock_state(shared);
    if category == "network" {
        state.total += 1;
        state.session += 1;
    }
    if debug_block_logging() {
        // Hosts/types only — never full URLs or page contents.
        eprintln!(
            "[rustbrave] block via={via} scope={} type={resource_type} dest={dest_host} origin={page_origin} source={source}",
            scope.label()
        );
    }
    let id = state.next_event_id;
    state.next_event_id += 1;
    state.events.push_back(BlockEvent {
        id,
        ts: now_secs(),
        tab_id,
        scope,
        page_origin: page_origin.to_string(),
        dest_host: dest_host.to_string(),
        resource_type: resource_type.to_string(),
        source: source.to_string(),
        via,
        category,
    });
    while state.events.len() > MAX_EVENTS {
        state.events.pop_front();
    }
}

/// Snapshot of retained events, oldest first.
pub fn events_snapshot(shared: &SharedBlock) -> Vec<BlockEvent> {
    lock_state(shared).events.iter().cloned().collect()
}

pub struct ProxyHandle {
    port: u16,
}

impl ProxyHandle {
    pub fn port(&self) -> u16 {
        self.port
    }
}

/// Bind an ephemeral loopback port and serve until the process exits.
pub fn start(engine: core::SharedEngine, shared: SharedBlock) -> io::Result<ProxyHandle> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let _ = thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if LIVE_CONNECTIONS.fetch_add(1, Ordering::Relaxed) >= MAX_CONNECTIONS {
                LIVE_CONNECTIONS.fetch_sub(1, Ordering::Relaxed);
                let mut stream = stream;
                let _ = stream.write_all(OVERLOADED);
                continue;
            }
            let engine = Arc::clone(&engine);
            let shared = Arc::clone(&shared);
            let _ = thread::spawn(move || {
                let _guard = ConnectionGuard;
                let _ = handle(stream, &engine, &shared);
            });
        }
    });
    Ok(ProxyHandle { port })
}

fn handle(
    mut client: TcpStream,
    engine: &core::SharedEngine,
    shared: &SharedBlock,
) -> io::Result<()> {
    // Bound the head-read phase only: a slow-loris client must not pin
    // a worker thread forever. Cleared once the head is parsed so
    // long-lived tunnels (WebSockets, SSE, streaming) are unaffected.
    let _ = client.set_read_timeout(Some(Duration::from_secs(30)));
    let Some(raw) = read_head(&mut client)? else {
        return Ok(());
    };
    let _ = client.set_read_timeout(None);
    let Some((head, body)) = split_head(&raw) else {
        return client.write_all(BAD_REQUEST);
    };
    let Some((method, target, version)) = request_line(&head) else {
        return client.write_all(BAD_REQUEST);
    };
    if method.eq_ignore_ascii_case("CONNECT") {
        return connect_tunnel(client, &target, &body, engine, shared);
    }
    forward_http(
        client, &method, &target, &version, &head, &body, engine, shared,
    )
}

fn connect_tunnel(
    mut client: TcpStream,
    target: &str,
    body: &[u8],
    engine: &core::SharedEngine,
    shared: &SharedBlock,
) -> io::Result<()> {
    // CONNECT takes `host:port` (port optional), never a userinfo or
    // whitespace-bearing authority. Reject before DNS so a hostile
    // local client cannot smuggle oddities into resolution or logs.
    if !valid_authority(target) {
        return client.write_all(BAD_REQUEST);
    }
    let Some(address) = connect_address(target, "https") else {
        return client.write_all(BAD_REQUEST);
    };
    let url = format!("https://{target}/");
    // Native interception (when installed) already decided with the
    // full URL and per-tab origin. Re-deciding here on the host alone
    // would defeat a path exception the native layer allowed, so the
    // proxy only tunnels in that mode. Fallback mode keeps the
    // host-level decision and records an unattributed Profile event.
    if !native_active(shared) {
        // No Referer exists inside a CONNECT tunnel: empty source (the
        // engine treats it as third-party, matching real subresources).
        match governed(shared, engine, &url, None, "other") {
            Ok(Some(source)) => {
                record_block(
                    shared,
                    None,
                    BlockScope::Profile,
                    "",
                    &crate::favicon::keyed_host(&url),
                    "other",
                    source.label(),
                    "proxy-connect",
                    "network",
                );
                return client.write_all(FORBIDDEN);
            }
            Err(()) => return client.write_all(BAD_REQUEST),
            Ok(None) => {}
        }
    }
    let Ok(mut server) = dial(&address) else {
        return client.write_all(BAD_GATEWAY);
    };
    let _ = server.set_read_timeout(Some(TUNNEL_IDLE));
    let _ = server.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = client.set_read_timeout(Some(TUNNEL_IDLE));
    let _ = client.set_write_timeout(Some(WRITE_TIMEOUT));
    client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
    if !body.is_empty() {
        server.write_all(body)?;
    }
    tunnel(client, server)
}

#[allow(clippy::too_many_arguments)] // one call site; bundles the live proxy context
fn forward_http(
    mut client: TcpStream,
    method: &str,
    target: &str,
    version: &str,
    head: &[u8],
    body: &[u8],
    engine: &core::SharedEngine,
    shared: &SharedBlock,
) -> io::Result<()> {
    let Some((scheme, authority, origin)) = split_target(target) else {
        return client.write_all(BAD_REQUEST);
    };
    // Absolute-form https:// targets must arrive as CONNECT tunnels;
    // forwarding one as cleartext would speak plain HTTP to a TLS
    // port. Reject instead of guessing.
    if scheme.eq_ignore_ascii_case("https") {
        return client.write_all(BAD_REQUEST);
    }
    let headers = header_block(head);
    // HTTP requests usually carry a Referer: attribute the request to
    // its page so per-site Shields-down and engine
    // third-party/domain rules use the real source. Referer is not
    // guaranteed (Referrer-Policy can strip it); without one the
    // decision falls back to empty-source semantics. CONNECT tunnels
    // have no such signal at all (SPEC v1.5).
    let referer = header_value(headers, "referer");
    let resource_type = infer_type(header_value(headers, "accept").as_deref());
    // Same single-decision rule as CONNECT: when native interception
    // is installed it already saw this exact URL, the real resource
    // type and the initiating tab, so a second proxy decision could
    // only disagree (for example on a Referer-derived origin).
    if !native_active(shared) {
        match governed(shared, engine, target, referer.as_deref(), resource_type) {
            Ok(Some(source)) => {
                let origin_host = referer
                    .as_deref()
                    .map(crate::favicon::keyed_host)
                    .unwrap_or_default();
                let scope = if origin_host.is_empty() {
                    BlockScope::Profile
                } else {
                    BlockScope::Page
                };
                record_block(
                    shared,
                    None,
                    scope,
                    &origin_host,
                    &crate::favicon::keyed_host(target),
                    resource_type,
                    source.label(),
                    "proxy-http",
                    "network",
                );
                return client.write_all(FORBIDDEN);
            }
            Err(()) => return client.write_all(BAD_REQUEST),
            Ok(None) => {}
        }
    }
    let Some(address) = connect_address(authority, scheme) else {
        return client.write_all(BAD_REQUEST);
    };
    let Ok(mut server) = dial(&address) else {
        return client.write_all(BAD_GATEWAY);
    };
    let _ = server.set_read_timeout(Some(HTTP_IDLE));
    let _ = server.set_write_timeout(Some(WRITE_TIMEOUT));
    let mut request = Vec::new();
    request.extend_from_slice(method.as_bytes());
    request.push(b' ');
    request.extend_from_slice(origin.as_bytes());
    request.push(b' ');
    request.extend_from_slice(version.as_bytes());
    request.extend_from_slice(b"\r\n");
    for line in header_lines(headers) {
        if line.is_empty() || is_hop_header(line) {
            continue;
        }
        request.extend_from_slice(line);
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"Connection: close\r\n\r\n");
    server.write_all(&request)?;

    if let Some(length) = content_length(headers) {
        let sent = body.len().min(length);
        server.write_all(&body[..sent])?;
        copy_exact(&mut client, &mut server, length - sent)?;
        let _ = server.shutdown(Shutdown::Write);
        io::copy(&mut server, &mut client)?;
    } else if is_chunked(headers) {
        server.write_all(body)?;
        tunnel(client, server)?;
    } else {
        server.write_all(body)?;
        let _ = server.shutdown(Shutdown::Write);
        io::copy(&mut server, &mut client)?;
    }
    Ok(())
}

/// Read until the end of the request head, keeping any bytes read past it.
fn read_head(stream: &mut TcpStream) -> io::Result<Option<Vec<u8>>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if find_bytes(&buffer, b"\r\n\r\n").is_some() {
            return Ok(Some(buffer));
        }
        if buffer.len() > MAX_HEAD {
            stream.write_all(
                b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )?;
            return Ok(None);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn split_head(raw: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let end = find_bytes(raw, b"\r\n\r\n")? + 4;
    Some((raw[..end].to_vec(), raw[end..].to_vec()))
}

fn request_line(head: &[u8]) -> Option<(String, String, String)> {
    let end = find_bytes(head, b"\r\n")?;
    let line = std::str::from_utf8(&head[..end]).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let version = parts.next()?.to_string();
    if parts.next().is_some() || !version.starts_with("HTTP/") {
        return None;
    }
    Some((method, target, version))
}

fn header_block(head: &[u8]) -> &[u8] {
    let without_end = head.strip_suffix(b"\r\n\r\n").unwrap_or(head);
    match find_bytes(without_end, b"\r\n") {
        Some(end) => &without_end[end + 2..],
        None => &[],
    }
}

fn header_lines(headers: &[u8]) -> impl Iterator<Item = &[u8]> {
    headers
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}

fn header_value(headers: &[u8], name: &str) -> Option<String> {
    for line in header_lines(headers) {
        let Some(colon) = line.iter().position(|byte| *byte == b':') else {
            continue;
        };
        if line[..colon].eq_ignore_ascii_case(name.as_bytes()) {
            return std::str::from_utf8(trim_ascii(&line[colon + 1..]))
                .ok()
                .map(str::to_string);
        }
    }
    None
}

/// Coarse resource-type inference from the Accept header for engine
/// `$media`-style rules. CONNECT requests have no headers to infer
/// from and always use "other".
fn infer_type(accept: Option<&str>) -> &'static str {
    let a = accept.unwrap_or("").to_ascii_lowercase();
    if a.contains("image/") {
        "image"
    } else if a.contains("text/css") {
        "stylesheet"
    } else if a.contains("javascript") || a.contains("ecmascript") {
        "script"
    } else if a.contains("video/") || a.contains("audio/") {
        "media"
    } else if a.contains("font") {
        "font"
    } else if a.contains("text/html") {
        "document"
    } else {
        "other"
    }
}

fn content_length(headers: &[u8]) -> Option<usize> {
    for line in header_lines(headers) {
        let Some(colon) = line.iter().position(|byte| *byte == b':') else {
            continue;
        };
        if !line[..colon].eq_ignore_ascii_case(b"content-length") {
            continue;
        }
        let value = trim_ascii(&line[colon + 1..]);
        return std::str::from_utf8(value).ok()?.parse().ok();
    }
    None
}

fn is_chunked(headers: &[u8]) -> bool {
    header_lines(headers).any(|line| {
        let Some(colon) = line.iter().position(|byte| *byte == b':') else {
            return false;
        };
        line[..colon].eq_ignore_ascii_case(b"transfer-encoding")
            && trim_ascii(&line[colon + 1..]).eq_ignore_ascii_case(b"chunked")
    })
}

fn is_hop_header(line: &[u8]) -> bool {
    let Some(colon) = line.iter().position(|byte| *byte == b':') else {
        return false;
    };
    line[..colon].eq_ignore_ascii_case(b"connection")
        || line[..colon].eq_ignore_ascii_case(b"proxy-connection")
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

/// Authority sanity shared by CONNECT targets and absolute-form HTTP
/// URLs: printable ASCII, bounded length, no userinfo. Spaces are
/// already impossible in a request line; this also keeps logs and DNS
/// inputs unambiguous.
fn valid_authority(authority: &str) -> bool {
    !authority.is_empty()
        && authority.len() <= 1024
        && !authority.contains('@')
        && authority.bytes().all(|byte| byte.is_ascii_graphic())
}

/// `(scheme, authority, origin-form path)` for an absolute http(s) URL.
fn split_target(target: &str) -> Option<(&str, &str, String)> {
    let (scheme, rest) = target.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if !valid_authority(authority) {
        return None;
    }
    let tail = &rest[authority_end..];
    let origin = if let Some(path) = tail.strip_prefix('/') {
        format!("/{}", path.split('#').next().unwrap_or(""))
    } else if let Some(query) = tail.strip_prefix('?') {
        format!("/{}", query.split('#').next().unwrap_or(""))
    } else {
        "/".to_string()
    };
    Some((scheme, authority, origin))
}

fn connect_address(authority: &str, scheme: &str) -> Option<String> {
    let default_port: u16 = if scheme.eq_ignore_ascii_case("https") {
        443
    } else {
        80
    };
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let after = &rest[end + 1..];
        let port = if after.is_empty() {
            default_port
        } else {
            after.strip_prefix(':')?.parse().ok()?
        };
        if host.is_empty() || port == 0 {
            return None;
        }
        return Some(format!("[{host}]:{port}"));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            if host.is_empty()
                || host.contains(':')
                || port.is_empty()
                || !port.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            (host, port.parse().ok()?)
        }
        None => (authority, default_port),
    };
    if host.is_empty() || port == 0 {
        return None;
    }
    Some(format!("{host}:{port}"))
}

/// Resolve `host:port` and connect with a bounded timeout (first
/// resolved address that connects wins). Replaces unbounded
/// `TcpStream::connect`, where an unresponsive peer could pin a
/// worker thread indefinitely.
fn dial(address: &str) -> io::Result<TcpStream> {
    let mut last_err: Option<io::Error> = None;
    for addr in address.to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(20)) {
            Ok(stream) => return Ok(stream),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "no resolved address")))
}

fn copy_exact(from: &mut TcpStream, to: &mut TcpStream, mut remaining: usize) -> io::Result<()> {
    let mut buffer = [0u8; 8192];
    while remaining > 0 {
        let take = remaining.min(buffer.len());
        let read = from.read(&mut buffer[..take])?;
        if read == 0 {
            return Ok(());
        }
        to.write_all(&buffer[..read])?;
        remaining -= read;
    }
    Ok(())
}

fn tunnel(mut client: TcpStream, mut server: TcpStream) -> io::Result<()> {
    let mut client_read = client.try_clone()?;
    let mut server_read = server.try_clone()?;
    thread::scope(|scope| {
        let upstream = scope.spawn(|| {
            let _ = io::copy(&mut client_read, &mut server);
            let _ = server.shutdown(Shutdown::Write);
        });
        let _ = io::copy(&mut server_read, &mut client);
        let _ = client.shutdown(Shutdown::Write);
        let _ = upstream.join();
    });
    Ok(())
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::{ProxyHandle, SharedBlock, new_shared, start};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::Duration;

    fn lists(text: &str) -> crate::core::SharedEngine {
        let mut set = adblock::lists::FilterSet::new(false);
        set.add_filter_list(text, adblock::lists::ParseOptions::default());
        std::sync::Arc::new(std::sync::Mutex::new(adblock::Engine::from_filter_set(
            set, true,
        )))
    }

    fn connect(proxy: &ProxyHandle) -> TcpStream {
        let stream = TcpStream::connect(("127.0.0.1", proxy.port())).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
    }

    fn read_head(stream: &mut TcpStream) -> String {
        let mut buffer = Vec::new();
        let mut byte = [0u8; 1];
        while !buffer.ends_with(b"\r\n\r\n") {
            let read = stream.read(&mut byte).unwrap();
            assert_ne!(read, 0, "connection closed before the response head");
            buffer.push(byte[0]);
        }
        String::from_utf8(buffer).unwrap()
    }

    fn read_all(stream: &mut TcpStream) -> String {
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        text
    }

    fn echo_server() -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 64];
            let read = stream.read(&mut buffer).unwrap();
            stream.write_all(&buffer[..read]).unwrap();
        });
        (port, handle)
    }

    fn http_server(body: &'static [u8]) -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                if stream.read(&mut byte).unwrap() == 0 {
                    return;
                }
                request.push(byte[0]);
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });
        (port, handle)
    }

    #[test]
    fn blocked_connect_gets_403() {
        let proxy = start(lists("||blocked.example^\n"), shared_on()).unwrap();
        let mut client = connect(&proxy);
        client
            .write_all(b"CONNECT blocked.example:443 HTTP/1.1\r\nHost: blocked.example:443\r\n\r\n")
            .unwrap();
        let response = read_all(&mut client);
        assert!(response.starts_with("HTTP/1.1 403 Forbidden"), "{response}");
    }

    #[test]
    fn allowed_connect_tunnels_bytes() {
        let (port, echo) = echo_server();
        let proxy = start(lists("||blocked.example^\n"), shared_on()).unwrap();
        let mut client = connect(&proxy);
        let request =
            format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        client.write_all(request.as_bytes()).unwrap();
        let response = read_head(&mut client);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        client.write_all(b"ping").unwrap();
        let mut echoed = [0u8; 4];
        client.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"ping");
        drop(client);
        echo.join().unwrap();
    }

    #[test]
    fn blocked_http_gets_403() {
        let proxy = start(lists("||blocked.example^\n"), shared_on()).unwrap();
        let mut client = connect(&proxy);
        client
            .write_all(b"GET http://blocked.example/x HTTP/1.1\r\nHost: blocked.example\r\n\r\n")
            .unwrap();
        let response = read_all(&mut client);
        assert!(response.starts_with("HTTP/1.1 403 Forbidden"), "{response}");
    }

    #[test]
    fn allowed_http_is_forwarded() {
        let (port, server) = http_server(b"hello");
        let proxy = start(lists("||blocked.example^\n"), shared_on()).unwrap();
        let mut client = connect(&proxy);
        let request =
            format!("GET http://127.0.0.1:{port}/x?q=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        client.write_all(request.as_bytes()).unwrap();
        let response = read_all(&mut client);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("hello"), "{response}");
        server.join().unwrap();
    }

    fn shared_on() -> SharedBlock {
        new_shared(true, Vec::new(), 0)
    }

    #[test]
    fn infer_type_from_accept() {
        assert_eq!(
            super::infer_type(Some("image/avif,image/webp,*/*")),
            "image"
        );
        assert_eq!(super::infer_type(Some("text/css")), "stylesheet");
        assert_eq!(super::infer_type(Some("application/javascript")), "script");
        assert_eq!(super::infer_type(Some("video/mp4")), "media");
        assert_eq!(
            super::infer_type(Some("text/html,application/xhtml+xml")),
            "document"
        );
        assert_eq!(super::infer_type(None), "other");
        assert_eq!(super::infer_type(Some("*/*")), "other");
    }

    #[test]
    fn blocked_requests_increment_counters() {
        let shared = shared_on();
        let proxy = start(
            lists("||blocked.example^\n"),
            std::sync::Arc::clone(&shared),
        )
        .unwrap();
        let mut client = connect(&proxy);
        client
            .write_all(b"CONNECT blocked.example:443 HTTP/1.1\r\nHost: blocked.example:443\r\n\r\n")
            .unwrap();
        let response = read_all(&mut client);
        assert!(response.starts_with("HTTP/1.1 403 Forbidden"), "{response}");
        let state = shared.lock().unwrap();
        assert_eq!(state.total, 1);
        assert_eq!(state.session, 1);
    }

    #[test]
    fn blocked_http_records_event_with_referer_origin() {
        let shared = shared_on();
        let proxy = start(
            lists("||blocked.example^\n"),
            std::sync::Arc::clone(&shared),
        )
        .unwrap();
        let mut client = connect(&proxy);
        client
            .write_all(b"GET http://blocked.example/x HTTP/1.1\r\nHost: blocked.example\r\nReferer: https://news.site/story\r\nAccept: image/png\r\n\r\n")
            .unwrap();
        let response = read_all(&mut client);
        assert!(response.starts_with("HTTP/1.1 403 Forbidden"), "{response}");
        let events = super::events_snapshot(&shared);
        assert_eq!(events.len(), 1);
        let ev = &events[0];
        assert_eq!(ev.page_origin, "news.site");
        assert_eq!(ev.dest_host, "blocked.example");
        assert_eq!(ev.resource_type, "image");
        assert_eq!(ev.source, "Filter rule");
        assert_eq!(ev.via, "proxy-http");
        assert_eq!(ev.category, "network");
        assert_eq!(ev.tab_id, None);
        assert_eq!(ev.scope, super::BlockScope::Page);
    }

    #[test]
    fn blocked_connect_records_unattributed_event() {
        let shared = shared_on();
        let proxy = start(
            lists("||blocked.example^\n"),
            std::sync::Arc::clone(&shared),
        )
        .unwrap();
        let mut client = connect(&proxy);
        client
            .write_all(b"CONNECT blocked.example:443 HTTP/1.1\r\nHost: blocked.example:443\r\n\r\n")
            .unwrap();
        let response = read_all(&mut client);
        assert!(response.starts_with("HTTP/1.1 403 Forbidden"), "{response}");
        let events = super::events_snapshot(&shared);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].page_origin, "");
        assert_eq!(events[0].scope, super::BlockScope::Profile);
        // Bundled 16-domain list also covers this host shape.
        assert_eq!(events[0].via, "proxy-connect");
        assert_eq!(events[0].dest_host, "blocked.example");
    }

    #[test]
    fn youtube_category_event_does_not_increment_network_total() {
        let shared = shared_on();
        super::record_block(
            &shared,
            Some(7),
            super::BlockScope::Tab,
            "youtube.com",
            "youtube.com",
            "youtube-player",
            "YouTube ad strip",
            "page-script",
            "youtube",
        );
        let state = shared.lock().unwrap();
        assert_eq!(state.total, 0);
        assert_eq!(state.session, 0);
        assert_eq!(state.events.len(), 1);
        assert_eq!(state.events[0].tab_id, Some(7));
    }

    #[test]
    fn disabled_blocker_tunnels_without_counting() {
        let (port, echo) = echo_server();
        let shared = new_shared(false, Vec::new(), 7);
        let proxy = start(lists("||127.0.0.1^\n"), std::sync::Arc::clone(&shared)).unwrap();
        let mut client = connect(&proxy);
        let request =
            format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        client.write_all(request.as_bytes()).unwrap();
        let response = read_head(&mut client);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let state = shared.lock().unwrap();
        assert_eq!(state.total, 7);
        assert_eq!(state.session, 0);
        drop(client);
        echo.join().unwrap();
    }

    #[test]
    fn shields_down_same_host_connect_is_not_blocked() {
        let (port, echo) = echo_server();
        let shared = new_shared(true, vec!["127.0.0.1".to_string()], 0);
        let proxy = start(lists("||127.0.0.1^\n"), std::sync::Arc::clone(&shared)).unwrap();
        let mut client = connect(&proxy);
        let request =
            format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        client.write_all(request.as_bytes()).unwrap();
        let response = read_head(&mut client);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert_eq!(shared.lock().unwrap().session, 0);
        drop(client);
        echo.join().unwrap();
    }

    #[test]
    fn shields_down_referer_allows_http_tracker() {
        let (port, server) = http_server(b"hello");
        let shared = new_shared(true, vec!["news.site".to_string()], 0);
        let rules = format!("||localhost:{port}^\n");
        let proxy = start(lists(&rules), std::sync::Arc::clone(&shared)).unwrap();
        let mut client = connect(&proxy);
        let request = format!(
            "GET http://localhost:{port}/x HTTP/1.1\r\nHost: localhost:{port}\r\nReferer: https://news.site/story\r\n\r\n"
        );
        client.write_all(request.as_bytes()).unwrap();
        let response = read_all(&mut client);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("hello"), "{response}");
        assert_eq!(shared.lock().unwrap().session, 0);
        server.join().unwrap();
    }

    #[test]
    fn exception_allows_proxied_request() {
        let (port, server) = http_server(b"ok");
        let rules = format!("||localhost:{port}^\n@@||localhost:{port}/ok/*\n");
        let proxy = start(lists(&rules), shared_on()).unwrap();
        let mut client = connect(&proxy);
        let request =
            format!("GET http://localhost:{port}/ok/x HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n");
        client.write_all(request.as_bytes()).unwrap();
        let response = read_all(&mut client);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        server.join().unwrap();
    }

    #[test]
    fn native_interception_flag_defaults_off_and_toggles() {
        let shared = shared_on();
        assert!(!shared.lock().unwrap().native_interception);
        super::set_native_active(&shared);
        assert!(shared.lock().unwrap().native_interception);
    }

    #[test]
    fn native_interception_stops_connect_decisions() {
        // The list would block this host in fallback mode. With native
        // interception installed the proxy must only tunnel: the native
        // layer owns the decision (and may have allowed a path rule the
        // host-only CONNECT view cannot see).
        let (port, echo) = echo_server();
        let shared = shared_on();
        super::set_native_active(&shared);
        let proxy = start(lists("||127.0.0.1^\n"), std::sync::Arc::clone(&shared)).unwrap();
        let mut client = connect(&proxy);
        let request =
            format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        client.write_all(request.as_bytes()).unwrap();
        let response = read_head(&mut client);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert_eq!(shared.lock().unwrap().session, 0);
        client.write_all(b"ping").unwrap();
        let mut echoed = [0u8; 4];
        client.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"ping");
        drop(client);
        echo.join().unwrap();
    }

    #[test]
    fn native_interception_stops_http_decisions() {
        let (port, server) = http_server(b"ok");
        let shared = shared_on();
        super::set_native_active(&shared);
        let proxy = start(lists("||127.0.0.1^\n"), std::sync::Arc::clone(&shared)).unwrap();
        let mut client = connect(&proxy);
        let request =
            format!("GET http://127.0.0.1:{port}/x HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        client.write_all(request.as_bytes()).unwrap();
        let response = read_all(&mut client);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("ok"), "{response}");
        assert_eq!(shared.lock().unwrap().session, 0);
        server.join().unwrap();
    }

    #[test]
    fn block_scope_labels_are_stable() {
        assert_eq!(super::BlockScope::Tab.label(), "tab");
        assert_eq!(super::BlockScope::Page.label(), "page");
        assert_eq!(super::BlockScope::Profile.label(), "profile");
    }

    #[test]
    fn authority_validation_rejects_userinfo_and_controls() {
        assert!(super::valid_authority("example.com:443"));
        assert!(super::valid_authority("[::1]:8080"));
        assert!(!super::valid_authority(""));
        assert!(!super::valid_authority("user@example.com"));
        assert!(!super::valid_authority("bad host"));
        assert!(!super::valid_authority("bad\thost"));
        assert!(!super::valid_authority(&"a".repeat(1025)));
    }

    #[test]
    fn absolute_url_with_userinfo_is_rejected() {
        let shared = shared_on();
        let proxy = start(lists(""), shared).unwrap();
        let mut client = connect(&proxy);
        client
            .write_all(b"GET http://user@example.com/x HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .unwrap();
        let response = read_all(&mut client);
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    }
}
