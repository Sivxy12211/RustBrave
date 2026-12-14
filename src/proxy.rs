//! Local HTTP/CONNECT filtering proxy for subresource blocking.
//!
//! WebView2 is pointed here with `ProxyConfig::Http`; every request is
//! matched against the bundled blocklist and the loaded filter lists.
//! Blocked requests get an empty `403 Forbidden`. Everything else is
//! forwarded or tunneled with std only.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::core;

const MAX_HEAD: usize = 64 * 1024;
const FORBIDDEN: &[u8] =
    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const BAD_REQUEST: &[u8] =
    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const BAD_GATEWAY: &[u8] =
    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Live blocker state shared between the UI thread (toggles, totals
/// display, settings flush) and the proxy worker threads.
#[derive(Debug)]
pub struct BlockState {
    pub enabled: bool,
    pub shields_off: Vec<String>,
    /// Lifetime blocked total (seeded from settings at startup).
    pub total: u64,
    /// Blocked since this process started.
    pub session: u64,
}

pub type SharedBlock = Arc<Mutex<BlockState>>;

pub fn new_shared(enabled: bool, shields_off: Vec<String>, total: u64) -> SharedBlock {
    Arc::new(Mutex::new(BlockState {
        enabled,
        shields_off,
        total,
        session: 0,
    }))
}

fn lock_state(shared: &SharedBlock) -> std::sync::MutexGuard<'_, BlockState> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Snapshot the switches, then run the shields-governed decision.
fn governed(
    shared: &SharedBlock,
    engine: &core::SharedEngine,
    url: &str,
    origin_url: Option<&str>,
    resource_type: &str,
) -> Result<bool, ()> {
    let (enabled, shields_off) = {
        let state = lock_state(shared);
        (state.enabled, state.shields_off.clone())
    };
    let eng = core::lock_engine(engine);
    core::blocked_governed(url, &eng, enabled, &shields_off, origin_url, resource_type)
}

fn note_blocked(shared: &SharedBlock) {
    let mut state = lock_state(shared);
    state.total += 1;
    state.session += 1;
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
            let engine = Arc::clone(&engine);
            let shared = Arc::clone(&shared);
            let _ = thread::spawn(move || {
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
    let Some(raw) = read_head(&mut client)? else {
        return Ok(());
    };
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
    let url = format!("https://{target}/");
    // No Referer exists inside a CONNECT tunnel: empty source (the
    // engine treats it as third-party, matching real subresources).
    match governed(shared, engine, &url, None, "other") {
        Ok(true) => {
            note_blocked(shared);
            return client.write_all(FORBIDDEN);
        }
        Err(()) => return client.write_all(BAD_REQUEST),
        Ok(false) => {}
    }
    let Ok(mut server) = TcpStream::connect(target) else {
        return client.write_all(BAD_GATEWAY);
    };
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
    let headers = header_block(head);
    // HTTP requests carry a Referer: attribute the request to its page
    // so per-site Shields-down and engine third-party/domain rules use
    // the real source. CONNECT tunnels have no such signal (SPEC v1.5).
    let referer = header_value(headers, "referer");
    let resource_type = infer_type(header_value(headers, "accept").as_deref());
    match governed(shared, engine, target, referer.as_deref(), resource_type) {
        Ok(true) => {
            note_blocked(shared);
            return client.write_all(FORBIDDEN);
        }
        Err(()) => return client.write_all(BAD_REQUEST),
        Ok(false) => {}
    }
    let Some(address) = connect_address(authority, scheme) else {
        return client.write_all(BAD_REQUEST);
    };
    let Ok(mut server) = TcpStream::connect(address) else {
        return client.write_all(BAD_GATEWAY);
    };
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

/// `(scheme, authority, origin-form path)` for an absolute http(s) URL.
fn split_target(target: &str) -> Option<(&str, &str, String)> {
    let (scheme, rest) = target.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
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
            if host.is_empty() || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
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
}
