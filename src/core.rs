//! Address-bar resolution and tracker blocking: the spec-proven core logic.
//!
//! Hand-written (no URL crate) because the approved spec cases define exact
//! output — e.g. `example.com` resolves to `https://example.com` with no
//! trailing slash added.

/// Bundled lite blocklist (v1). Suffix-matched on a dot boundary.
pub const BLOCKLIST: &[&str] = &[
    "adservice.google.com",
    "amazon-adsystem.com",
    "bat.bing.net",
    "casalemedia.com",
    "connect.facebook.net",
    "criteo.com",
    "doubleclick.net",
    "facebook.net",
    "google-analytics.com",
    "googlesyndication.com",
    "googletagmanager.com",
    "pagead2.googlesyndication.com",
    "pubmatic.com",
    "quantserve.com",
    "rubiconproject.com",
    "scorecardresearch.com",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchEngine {
    Google,
    DuckDuckGo,
    Brave,
}

impl SearchEngine {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "google" => Some(Self::Google),
            "duckduckgo" => Some(Self::DuckDuckGo),
            "brave" => Some(Self::Brave),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::DuckDuckGo => "duckduckgo",
            Self::Brave => "brave",
        }
    }

    fn prefix(&self) -> &'static str {
        match self {
            Self::Google => "https://www.google.com/search?q=",
            Self::DuckDuckGo => "https://duckduckgo.com/?q=",
            Self::Brave => "https://search.brave.com/search?q=",
        }
    }
}

pub fn engine_or_google(name: &str) -> SearchEngine {
    SearchEngine::parse(name).unwrap_or(SearchEngine::Google)
}

pub fn search_url(engine: SearchEngine, query: &str) -> String {
    format!("{}{}", engine.prefix(), form_encode(query))
}

/// Resolve address-bar text to a final URL: navigate when it looks like a
/// URL, otherwise search Google. Explicit `http://` upgrades to `https://`
/// except for local hosts.
#[cfg(test)]
pub fn resolve_address(text: &str) -> String {
    resolve_address_with_engine(text, SearchEngine::Google)
}

pub fn resolve_address_with_engine(text: &str, engine: SearchEngine) -> String {
    let t = text.trim();
    if t.is_empty() {
        return search_url(engine, t);
    }
    if t.chars().any(char::is_whitespace) {
        return search_url(engine, t);
    }
    if let Some(rest) = strip_scheme(t, "https://") {
        return format!("https://{}{}", lower_host(rest), host_rest(rest));
    }
    if let Some(rest) = strip_scheme(t, "http://") {
        let scheme = if is_local_host(host_of(rest)) {
            "http"
        } else {
            "https"
        };
        return format!("{scheme}://{}{}", lower_host(rest), host_rest(rest));
    }
    let host = host_of(t);
    if valid_hostport(host) && is_local_host(host) {
        return format!("http://{}{}", lower_host(t), host_rest(t));
    }
    if valid_hostport(host) && looks_like_url(host) {
        return format!("https://{}{}", lower_host(t), host_rest(t));
    }
    search_url(engine, t)
}

/// Normalize a user-entered shortcut target into a real http(s) URL.
///
/// Unlike address resolution this never falls back to a search: a
/// shortcut that silently became a search would look like a broken
/// tile. Rejects non-web schemes, userinfo, whitespace, control
/// characters, and hosts that are not a domain, IP, or local name.
pub fn normalize_shortcut_url(text: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty()
        || t.len() > 2048
        || t.contains('@')
        || t.contains('\\')
        || t.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let url = if let Some(rest) = strip_scheme(t, "https://") {
        format!("https://{rest}")
    } else if let Some(rest) = strip_scheme(t, "http://") {
        format!("http://{rest}")
    } else if t.contains("://") {
        // javascript:, data:, file:, about: ... are not shortcuts.
        return None;
    } else {
        format!("https://{t}")
    };
    let rest = url.split_once("://")?.1;
    let hostport = host_of(rest);
    if !valid_hostport(hostport) || !(looks_like_url(hostport) || is_local_host(hostport)) {
        return None;
    }
    Some(lower_host_segment(&url))
}

/// Display title for a shortcut: the user's text when present, else the
/// host without `www.`. Control characters are stripped and the result
/// is bounded so a hostile title cannot distort the New Tab layout.
pub fn shortcut_title(input: &str, url: &str) -> String {
    let typed: String = input.chars().filter(|c| !c.is_control()).take(64).collect();
    let typed = typed.trim();
    let title = if typed.is_empty() {
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        host_of(rest).trim_start_matches("www.").to_string()
    } else {
        typed.to_string()
    };
    if title.is_empty() {
        url.to_string()
    } else {
        title
    }
}

/// Like [`is_blocked_with_lists`] with no lists loaded: only the bundled
/// v1 blocklist applies. Used by tests as the bundled baseline.
/// Like [`is_blocked`], plus the user's filter lists. The bundled list is
/// absolute: a list exception cannot unblock it.
/// Shared adblock engine (Brave's `adblock` crate) behind a mutex:
/// proxy worker threads and the UI thread check through one lock.
pub type SharedEngine = std::sync::Arc<std::sync::Mutex<adblock::Engine>>;

pub fn lock_engine(engine: &SharedEngine) -> std::sync::MutexGuard<'_, adblock::Engine> {
    engine.lock().unwrap_or_else(|p| p.into_inner())
}

/// Build an engine from raw list texts (startup + CLI paths).
pub fn engine_from_texts(texts: &[&str]) -> adblock::Engine {
    let mut set = adblock::lists::FilterSet::new(false);
    for text in texts {
        set.add_filter_list(text, adblock::lists::ParseOptions::default());
    }
    adblock::Engine::from_filter_set(set, true)
}

/// Which layer produced a block decision. Recorded on verified
/// block events so the UI can explain *why* a request was stopped
/// without inventing a matched rule the engine does not expose
/// (adblock 0.11's `BlockerResult` carries only `matched`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockSource {
    /// The bundled 16-domain lite blocklist (`BLOCKLIST`).
    Bundled,
    /// A user-installed filter list via the adblock engine.
    FilterList,
}

impl BlockSource {
    /// Human-readable source label for block events / the UI.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Bundled => "Bundled tracker list",
            Self::FilterList => "Filter rule",
        }
    }
}

/// Shields-governed decision with provenance: `Ok(None)` = allowed,
/// `Ok(Some(source))` = blocked by that layer. Master blocker off
/// allows everything; shields down for the effective origin allows;
/// otherwise the bundled list (absolute) then the adblock engine
/// decide. The effective origin is the page the request belongs to:
/// its keyed host decides Shields, and the full source URL drives
/// engine third-party/domain matching. Without an origin the
/// request's own keyed host is effective and the source is empty
/// (which the engine treats as third-party — pinned by
/// `governed_third_party_semantics`). Malformed URLs error before
/// any policy is consulted.
pub fn decide_blocked(
    url: &str,
    engine: &adblock::Engine,
    blocker_on: bool,
    shields_off: &[String],
    origin_url: Option<&str>,
    resource_type: &str,
) -> Result<Option<BlockSource>, ()> {
    let host = url_target(url)?;
    if !blocker_on {
        return Ok(None);
    }
    let keyed_fallback = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let effective = match origin_url {
        Some(origin) if !origin.is_empty() => crate::favicon::keyed_host(origin),
        _ => keyed_fallback,
    };
    if shields_off.iter().any(|h| h == &effective) {
        return Ok(None);
    }
    if bundled_blocks(&host) {
        return Ok(Some(BlockSource::Bundled));
    }
    // The engine matches hosts case-sensitively; browsers always send
    // lowercase hosts, but CLI input might not — normalize the host
    // segment (path case is preserved).
    let engine_url = lower_host_segment(url);
    let request =
        adblock::request::Request::new(&engine_url, origin_url.unwrap_or(""), resource_type)
            .map_err(|_| ())?;
    Ok(engine
        .check_network_request(&request)
        .matched
        .then_some(BlockSource::FilterList))
}

/// Boolean form of [`decide_blocked`] (CLI/spec compatibility).
pub fn blocked_governed(
    url: &str,
    engine: &adblock::Engine,
    blocker_on: bool,
    shields_off: &[String],
    origin_url: Option<&str>,
    resource_type: &str,
) -> Result<bool, ()> {
    decide_blocked(
        url,
        engine,
        blocker_on,
        shields_off,
        origin_url,
        resource_type,
    )
    .map(|decision| decision.is_some())
}

/// Upper bound on one injected cosmetic stylesheet, in bytes. Rules past
/// the cap are dropped in deterministic (sorted) order.
const COSMETIC_CSS_MAX: usize = 1024 * 1024;

/// Cosmetic resources for one URL: the stylesheet built from URL-specific
/// rules, plus the exception set and generichide flag that gate the
/// generic class/id sweep ([`generic_cosmetic_css`]).
pub struct UrlCosmetic {
    pub css: String,
    /// Stylesheet rules actually pushed (hide selectors + procedural
    /// CSS pairs that passed the breakout guard and fit the cap).
    /// Reported to the UI as the cosmetic-filter count for the page;
    /// never merged into the network-block count.
    pub rules: usize,
    pub exceptions: std::collections::HashSet<String>,
    pub generichide: bool,
}

/// Build the URL-specific cosmetic stylesheet for `url`. Only rules the
/// engine can express as pure CSS are included: hide selectors
/// (`display: none`) and procedural/action filters whose `as_css`
/// succeeds. Scriptlet injections are deliberately not used: executing
/// list-supplied JavaScript inside pages is a trust boundary this browser
/// does not cross. True procedural filters (e.g. `:has-text`) are skipped
/// rather than approximated.
pub fn url_cosmetic(engine: &adblock::Engine, url: &str) -> UrlCosmetic {
    let resources = engine.url_cosmetic_resources(url);
    let mut css = String::new();
    let mut rules = 0usize;
    let mut hide: Vec<String> = resources.hide_selectors.into_iter().collect();
    hide.sort();
    for sel in &hide {
        if push_css_rule(&mut css, sel, "display: none !important") {
            rules += 1;
        }
    }
    let mut extra: Vec<(String, String)> = Vec::new();
    for json in &resources.procedural_actions {
        if let Ok(parsed) =
            serde_json::from_str::<adblock::cosmetic_filter_cache::ProceduralOrActionFilter>(json)
            && let Some(pair) = parsed.as_css()
        {
            extra.push(pair);
        }
    }
    extra.sort();
    for (sel, style) in &extra {
        if push_css_rule(&mut css, sel, style) {
            rules += 1;
        }
    }
    UrlCosmetic {
        css,
        rules,
        exceptions: resources.exceptions,
        generichide: resources.generichide,
    }
}

/// Stylesheet for generic (`##`) rules matching classes/ids present on a
/// page. `exceptions` comes from [`url_cosmetic`] for the same URL.
/// Callers must skip this sweep when `generichide` is set.
pub fn generic_cosmetic_css(
    engine: &adblock::Engine,
    classes: &[String],
    ids: &[String],
    exceptions: &std::collections::HashSet<String>,
) -> (String, usize) {
    let mut sels = engine.hidden_class_id_selectors(classes.iter(), ids.iter(), exceptions);
    sels.sort();
    sels.dedup();
    let mut css = String::new();
    let mut rules = 0usize;
    for sel in &sels {
        if push_css_rule(&mut css, sel, "display: none !important") {
            rules += 1;
        }
    }
    (css, rules)
}

/// Where a suggestion came from. Serialized to the UI as
/// "bookmark" | "history".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionKind {
    Bookmark,
    History,
}

impl SuggestionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SuggestionKind::Bookmark => "bookmark",
            SuggestionKind::History => "history",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub url: String,
    pub title: String,
    pub kind: SuggestionKind,
}

/// Ranked local suggestions for the address bar and new-tab search box.
///
/// Matching is case-insensitive substring over URL and title. Ranking:
/// URL-prefix match (after scheme/www stripping) beats URL substring,
/// which beats title substring; at equal quality bookmarks beat history
/// and newer entries beat older ones (store order is chronological).
/// An empty query returns the most recent bookmarks and history.
/// Results are deduplicated by URL; a bookmark wins over a history
/// entry for the same URL.
pub fn suggestions(
    bookmarks: &[crate::store::Bookmark],
    history: &[crate::store::HistoryEntry],
    query: &str,
    limit: usize,
) -> Vec<Suggestion> {
    let q = query.trim().to_lowercase();
    let mut scored: Vec<(i32, bool, i64, Suggestion)> = Vec::new();
    let mut consider = |url: &str, title: &str, ts: i64, bookmark: bool| {
        let tier = if q.is_empty() {
            1
        } else {
            match match_tier(&q, url, title) {
                Some(t) => t,
                None => return,
            }
        };
        scored.push((
            tier,
            bookmark,
            ts,
            Suggestion {
                url: url.to_string(),
                title: title.to_string(),
                kind: if bookmark {
                    SuggestionKind::Bookmark
                } else {
                    SuggestionKind::History
                },
            },
        ));
    };
    for b in bookmarks {
        consider(&b.url, &b.title, b.ts, true);
    }
    for h in history {
        consider(&h.url, &h.title, h.ts, false);
    }
    scored.sort_by_key(|x| std::cmp::Reverse((x.0, x.1, x.2)));
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (_, _, _, s) in scored {
        if seen.insert(s.url.clone()) {
            out.push(s);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn match_tier(q: &str, url: &str, title: &str) -> Option<i32> {
    let bare = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let bare = bare.strip_prefix("www.").unwrap_or(bare);
    if bare.to_lowercase().starts_with(q) {
        Some(3)
    } else if url.to_lowercase().contains(q) {
        Some(2)
    } else if title.to_lowercase().contains(q) {
        Some(1)
    } else {
        None
    }
}

/// Autocomplete endpoint for opt-in remote suggestions. Plain HTTP by
/// design: the browser carries no TLS client, and the endpoint answers
/// over HTTP. Only used when the user enables remote suggestions.
pub fn suggest_remote_url(query: &str) -> String {
    format!(
        "http://suggestqueries.google.com/complete/search?client=firefox&q={}",
        form_encode(query)
    )
}

/// Parse a suggest response (`[query, [completions...], ...]`) into at
/// most `limit` completion strings. Malformed bodies yield an empty vec.
pub fn parse_suggest_response(body: &str, limit: usize) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let Some(arr) = value.get(1).and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(serde_json::Value::as_str)
        .take(limit)
        .map(str::to_string)
        .collect()
}

/// Push one `selector{style}` rule if it passes the breakout guard
/// and fits the cap. Returns whether the rule was pushed.
fn push_css_rule(css: &mut String, selector: &str, style: &str) -> bool {
    if !css_selector_ok(selector) || !css_selector_ok(style) {
        return false;
    }
    let rule = format!("{selector}{{{style}}}");
    if css.len() + rule.len() <= COSMETIC_CSS_MAX {
        css.push_str(&rule);
        true
    } else {
        false
    }
}

/// Selectors and styles come from user-installed filter lists; refuse
/// anything that could break out of the stylesheet being injected.
fn css_selector_ok(text: &str) -> bool {
    !text.contains(['{', '}', '<'])
}

/// Lowercase only the host[:port] segment of a URL.
fn lower_host_segment(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    format!(
        "{scheme}://{}{}",
        host_of(rest).to_ascii_lowercase(),
        host_rest(rest)
    )
}

fn bundled_blocks(host: &str) -> bool {
    BLOCKLIST
        .iter()
        .any(|d| host == *d || host.strip_suffix(d).is_some_and(|pre| pre.ends_with('.')))
}

/// Validate an http(s) URL and return its lowercase host without a port.
fn url_target(url: &str) -> Result<String, ()> {
    let rest = url
        .split_once("://")
        .and_then(|(scheme, rest)| {
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
                Some(rest)
            } else {
                None
            }
        })
        .ok_or(())?;
    let hostport = host_of(rest);
    let (host, bracketed) = strip_port(hostport);
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if !valid_block_host(&host, bracketed) {
        return Err(());
    }
    Ok(host)
}

/// Counts from one parsed list: supported rules kept and lines skipped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RuleCounts {
    pub rules: usize,
    pub skipped: usize,
}

/// Parsed EasyList-subset counts from one or more lists. Request
/// matching itself lives in the Brave adblock engine (see
/// `blocked_governed`); this set only tallies supported rules vs
/// skipped lines for the `lists` summaries.
#[derive(Debug, Clone, Default)]
pub struct FilterSet {
    blocks: usize,
    exceptions: usize,
}

impl FilterSet {
    /// Parse list text. Comments and headers are ignored uncounted; rules
    /// outside the supported subset are skipped and counted.
    pub fn parse(text: &str) -> (Self, RuleCounts) {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut set = Self::default();
        let mut counts = RuleCounts::default();
        for raw in text.lines() {
            let line = raw.trim_matches(|c: char| c.is_ascii_whitespace());
            if line.is_empty() || line.starts_with('!') || line.starts_with("[Adblock") {
                continue;
            }
            if ["##", "#@#", "#$#", "#?#"]
                .iter()
                .any(|marker| line.contains(marker))
            {
                counts.skipped += 1;
                continue;
            }
            if line.starts_with('#') {
                continue;
            }
            if line.contains('$')
                || line.chars().any(|c| c.is_ascii_whitespace())
                || is_regex_rule(line)
            {
                counts.skipped += 1;
                continue;
            }
            match parse_rule(line) {
                Some(exception) => {
                    if exception {
                        set.exceptions += 1;
                    } else {
                        set.blocks += 1;
                    }
                    counts.rules += 1;
                }
                None => counts.skipped += 1,
            }
        }
        (set, counts)
    }
}

fn is_regex_rule(line: &str) -> bool {
    line.len() >= 2 && line.starts_with('/') && line.ends_with('/')
}

/// Syntax-check one subset rule line and report whether it is an
/// exception (`@@`). Validity mirrors the former matcher exactly:
/// after stripping `@@`, a `||`/`|` anchor prefix and a trailing
/// `|` suffix, the pattern must be non-empty and contain no
/// further `|`. (Matching itself is the adblock engine's job;
/// this only feeds the supported/skipped counts.)
fn parse_rule(line: &str) -> Option<bool> {
    let (exception, rest) = match line.strip_prefix("@@") {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let rest = if let Some(rest) = rest.strip_prefix("||") {
        rest
    } else if let Some(rest) = rest.strip_prefix('|') {
        rest
    } else {
        rest
    };
    let rest = rest.strip_suffix('|').unwrap_or(rest);
    if rest.is_empty() || rest.contains('|') {
        return None;
    }
    Some(exception)
}

/// application/x-www-form-urlencoded style: space becomes `+`, unreserved
/// bytes stay literal, everything else is uppercase `%XX` of its UTF-8 bytes.
fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn strip_scheme<'a>(text: &'a str, scheme: &str) -> Option<&'a str> {
    let prefix = text.get(..scheme.len())?;
    if prefix.eq_ignore_ascii_case(scheme) {
        Some(&text[scheme.len()..])
    } else {
        None
    }
}

/// Byte index where the host[:port] segment ends (first `/`, `?` or `#`).
fn host_end(text: &str) -> usize {
    text.find(['/', '?', '#']).unwrap_or(text.len())
}

fn host_of(text: &str) -> &str {
    &text[..host_end(text)]
}

fn host_rest(text: &str) -> &str {
    &text[host_end(text)..]
}

fn lower_host(text: &str) -> String {
    host_of(text).to_lowercase()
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

fn valid_hostport(hostport: &str) -> bool {
    if hostport.is_empty() {
        return false;
    }
    if let Some(rest) = hostport.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((inside, after)) => {
                !inside.is_empty()
                    && (after.is_empty()
                        || after.strip_prefix(':').is_some_and(|p| {
                            !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())
                        }))
            }
            None => false,
        };
    }
    match hostport.split_once(':') {
        Some((host, port)) => {
            !host.is_empty() && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
        }
        None => true,
    }
}

fn is_local_host(hostport: &str) -> bool {
    let (host, bracketed) = strip_port(hostport);
    if bracketed {
        return host.eq_ignore_ascii_case("::1");
    }
    if host.eq_ignore_ascii_case("localhost") || host == "0.0.0.0" {
        return true;
    }
    // Loopback range 127.0.0.0/8.
    let mut parts = host.split('.');
    parts.next() == Some("127") && is_ipv4(host)
}

fn is_ipv4(host: &str) -> bool {
    let mut count = 0;
    for part in host.split('.') {
        count += 1;
        if part.is_empty()
            || part.len() > 3
            || !part.bytes().all(|b| b.is_ascii_digit())
            || part.parse::<u32>().map_or(true, |n| n > 255)
        {
            return false;
        }
    }
    count == 4
}

fn looks_like_url(hostport: &str) -> bool {
    let (host, bracketed) = strip_port(hostport);
    if bracketed || is_ipv4(host) {
        return bracketed || is_ipv4(host);
    }
    let mut labels = host.split('.');
    let first = labels.next().unwrap_or_default();
    if first.is_empty() {
        return false;
    }
    let mut any_dot = false;
    for label in std::iter::once(first).chain(labels) {
        any_dot = true;
        if label.is_empty()
            || label.len() > 63
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    any_dot && host.contains('.')
}

fn valid_block_host(host: &str, bracketed: bool) -> bool {
    if host.is_empty() {
        return false;
    }
    if bracketed {
        return host
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.');
    }
    !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// Dangerous executable/script extensions held for explicit Keep/Discard.
const DANGEROUS_EXTENSIONS: &[&str] = &[
    "exe", "msi", "bat", "cmd", "ps1", "vbs", "js", "jar", "scr", "com", "reg", "lnk",
];

/// Derive the sanitized download filename: Content-Disposition filename
/// wins over the URL's last path segment (percent-decoded); empty or
/// whitespace-only header counts as absent. Always non-empty.
/// The single history-recording gate: incognito tabs never record,
/// normal tabs record http/https only.
pub fn should_record(is_incognito: bool, url: &str) -> bool {
    !is_incognito && (url.starts_with("https://") || url.starts_with("http://"))
}

pub fn download_name(url: &str, filename: Option<&str>) -> String {
    let header = filename.map(str::trim).filter(|f| !f.is_empty());
    let (raw, from_url) = match header {
        Some(h) => (h.to_string(), false),
        None => (url_segment(url), true),
    };
    let base = basename(&raw);
    let decoded = if from_url {
        percent_decode(base)
    } else {
        base.to_string()
    };
    sanitize_download_name(&decoded)
}

/// Disk collision handling: `name`, then `name (1).ext`, `name (2).ext`, …
pub fn dedup_name(name: &str, exists: impl Fn(&str) -> bool) -> String {
    if !exists(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let mut n = 1u32;
    loop {
        let candidate = cap_len(&format!("{stem} ({n}){ext}"));
        if !exists(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

pub fn is_dangerous(name: &str) -> bool {
    let Some(dot) = name.rfind('.') else {
        return false;
    };
    if dot == 0 {
        return false;
    }
    let ext = &name[dot + 1..];
    DANGEROUS_EXTENSIONS
        .iter()
        .any(|d| ext.eq_ignore_ascii_case(d))
}

pub fn partial_name(final_name: &str) -> String {
    format!("{final_name}.crdownload")
}

fn url_segment(url: &str) -> String {
    let after_authority = match url.split_once("://") {
        Some((_, rest)) => match rest.find('/') {
            Some(i) => &rest[i..],
            None => "",
        },
        None => url,
    };
    let path = after_authority.split(['?', '#']).next().unwrap_or("");
    path.rsplit('/').next().unwrap_or("").to_string()
}

fn basename(candidate: &str) -> &str {
    candidate.rsplit(['/', '\\']).next().unwrap_or("")
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn sanitize_download_name(candidate: &str) -> String {
    let replaced: String = candidate
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (c as u32) < 0x20
                || (c as u32) == 0x7F
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = replaced
        .trim_start_matches(' ')
        .trim_end_matches([' ', '.']);
    if trimmed.is_empty() {
        return "download".to_string();
    }
    let reserved = if is_reserved_name(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    };
    cap_len(&reserved)
}

fn is_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("");
    if stem.is_empty() || !stem.is_ascii() {
        return false;
    }
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix)
            && rest.len() == 1
            && rest
                .bytes()
                .next()
                .is_some_and(|b| (b'1'..=b'9').contains(&b))
        {
            return true;
        }
    }
    false
}

fn cap_len(name: &str) -> String {
    if name.len() <= 255 {
        return name.to_string();
    }
    if let Some(dot) = name.rfind('.') {
        let (stem, ext) = name.split_at(dot);
        if !stem.is_empty() && ext.len() <= 33 {
            let keep = 255 - ext.len();
            return format!("{}{}", truncate_bytes(stem, keep), ext);
        }
    }
    truncate_bytes(name, 255).to_string()
}

fn truncate_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::{
        FilterSet, dedup_name, download_name, is_dangerous, partial_name, resolve_address,
    };

    #[test]
    fn resolve_domain_adds_https_without_trailing_slash() {
        assert_eq!(resolve_address("example.com"), "https://example.com");
    }

    #[test]
    fn resolve_lowercases_host_but_preserves_path_case() {
        assert_eq!(
            resolve_address("Example.COM/SomePath"),
            "https://example.com/SomePath"
        );
    }

    #[test]
    fn resolve_keeps_explicit_https_url() {
        assert_eq!(
            resolve_address("https://example.com/a?b=1"),
            "https://example.com/a?b=1"
        );
    }

    #[test]
    fn resolve_upgrades_explicit_http() {
        assert_eq!(resolve_address("http://example.com"), "https://example.com");
    }

    #[test]
    fn resolve_searches_multiword_text() {
        assert_eq!(
            resolve_address("hello world"),
            "https://www.google.com/search?q=hello+world"
        );
    }

    #[test]
    fn shortcut_urls_require_a_real_web_target() {
        assert_eq!(
            super::normalize_shortcut_url("example.com").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            super::normalize_shortcut_url("  HTTP://Example.COM/Path?q=1  ").as_deref(),
            Some("http://example.com/Path?q=1")
        );
        assert_eq!(
            super::normalize_shortcut_url("localhost:3000").as_deref(),
            Some("https://localhost:3000")
        );
        assert_eq!(
            super::normalize_shortcut_url("http://127.0.0.1:8080/x").as_deref(),
            Some("http://127.0.0.1:8080/x")
        );
        // Not shortcuts: searches, other schemes, userinfo, bare labels.
        assert_eq!(super::normalize_shortcut_url("hello world"), None);
        assert_eq!(super::normalize_shortcut_url("javascript:alert(1)"), None);
        assert_eq!(
            super::normalize_shortcut_url("https://user@example.com"),
            None
        );
        assert_eq!(super::normalize_shortcut_url("https://"), None);
        assert_eq!(super::normalize_shortcut_url("intranet"), None);
        assert_eq!(
            super::normalize_shortcut_url("https://example.com/a b"),
            None
        );
    }

    #[test]
    fn shortcut_titles_fall_back_to_the_host() {
        assert_eq!(
            super::shortcut_title("", "https://www.example.com/x"),
            "example.com"
        );
        assert_eq!(
            super::shortcut_title("  Docs\t", "https://docs.example.com"),
            "Docs"
        );
        let long = "x".repeat(200);
        assert_eq!(super::shortcut_title(&long, "https://e.com").len(), 64);
    }

    #[test]
    fn resolve_searches_single_word() {
        assert_eq!(
            resolve_address("rustbrave"),
            "https://www.google.com/search?q=rustbrave"
        );
    }

    #[test]
    fn resolve_localhost_stays_http() {
        assert_eq!(
            resolve_address("localhost:3000/dev"),
            "http://localhost:3000/dev"
        );
    }

    #[test]
    fn resolve_encodes_search_specials() {
        assert_eq!(
            resolve_address("a+b & c?"),
            "https://www.google.com/search?q=a%2Bb+%26+c%3F"
        );
    }

    #[test]
    fn resolve_encodes_search_unicode() {
        assert_eq!(
            resolve_address("İstanbul straße"),
            "https://www.google.com/search?q=%C4%B0stanbul+stra%C3%9Fe"
        );
    }

    #[test]
    fn resolve_encodes_search_emoji() {
        assert_eq!(
            resolve_address("hi 👀"),
            "https://www.google.com/search?q=hi+%F0%9F%91%80"
        );
    }

    #[test]
    fn resolve_trims_surrounding_whitespace() {
        assert_eq!(resolve_address("  example.com  "), "https://example.com");
    }

    #[test]
    fn resolve_bare_ipv4_navigates() {
        assert_eq!(resolve_address("8.8.8.8"), "https://8.8.8.8");
    }

    #[test]
    fn resolve_loopback_ip_stays_http() {
        assert_eq!(
            resolve_address("127.0.0.1:8080/x"),
            "http://127.0.0.1:8080/x"
        );
    }

    #[test]
    fn blocked_matches_tracker_subdomain() {
        assert_eq!(
            bundled("https://www.google-analytics.com/analytics.js"),
            Ok(true)
        );
        assert_eq!(bundled("https://sub.doubleclick.net/banner"), Ok(true));
    }

    #[test]
    fn blocked_allows_plain_site() {
        assert_eq!(bundled("https://example.com"), Ok(false));
    }

    #[test]
    fn blocked_suffix_trap_is_allowed() {
        assert_eq!(bundled("https://notdoubleclick.net"), Ok(false));
        assert_eq!(bundled("https://doubleclick.net.evil.example/"), Ok(false));
    }

    #[test]
    fn blocked_rejects_malformed_url() {
        assert_eq!(bundled("not-a-url"), Err(()));
        assert_eq!(bundled("ftp://example.com"), Err(()));
        assert_eq!(bundled("https://"), Err(()));
    }

    #[test]
    fn blocked_is_case_insensitive_on_host() {
        assert_eq!(bundled("HTTPS://WWW.GOOGLE-ANALYTICS.COM/x"), Ok(true));
    }

    #[test]
    fn should_record_never_for_incognito() {
        assert!(!super::should_record(true, "https://example.com/"));
        assert!(!super::should_record(true, "http://example.com/"));
        assert!(super::should_record(false, "https://example.com/"));
        assert!(super::should_record(false, "http://example.com/"));
        assert!(!super::should_record(false, "data:text/html,hi"));
        assert!(!super::should_record(false, "about:blank"));
    }

    #[test]
    fn search_url_builds_all_engines() {
        assert_eq!(
            super::search_url(super::SearchEngine::Google, "hello world"),
            "https://www.google.com/search?q=hello+world"
        );
        assert_eq!(
            super::search_url(super::SearchEngine::DuckDuckGo, "rustbrave"),
            "https://duckduckgo.com/?q=rustbrave"
        );
        assert_eq!(
            super::search_url(super::SearchEngine::Brave, "rustbrave"),
            "https://search.brave.com/search?q=rustbrave"
        );
        assert_eq!(
            super::engine_or_google("duckduckgo"),
            super::SearchEngine::DuckDuckGo
        );
        assert_eq!(super::engine_or_google("bing"), super::SearchEngine::Google);
        assert_eq!(super::engine_or_google(""), super::SearchEngine::Google);
    }

    #[test]
    fn resolve_with_engine_uses_chosen_search_only_for_searches() {
        assert_eq!(
            super::resolve_address_with_engine("hello world", super::SearchEngine::Brave),
            "https://search.brave.com/search?q=hello+world"
        );
        assert_eq!(
            super::resolve_address_with_engine("example.com", super::SearchEngine::DuckDuckGo),
            "https://example.com"
        );
    }

    #[test]
    fn download_name_from_url_variants() {
        assert_eq!(
            download_name("https://example.com/files/report.pdf", None),
            "report.pdf"
        );
        assert_eq!(download_name("https://example.com/", None), "download");
        assert_eq!(download_name("https://example.com", None), "download");
        assert_eq!(download_name("https://example.com/get?id=42", None), "get");
        assert_eq!(
            download_name("https://example.com/my%20file.zip", None),
            "my file.zip"
        );
        assert_eq!(
            download_name("https://example.com/a%2Fb.txt", None),
            "a_b.txt"
        );
        assert_eq!(
            download_name("https://example.com/a+b.txt", None),
            "a+b.txt"
        );
        assert_eq!(
            download_name("https://example.com/stra%C3%9Fe.zip", None),
            "straße.zip"
        );
    }

    #[test]
    fn download_name_header_sanitize_variants() {
        let u = "https://example.com/x";
        assert_eq!(
            download_name(u, Some("My Report (final).pdf")),
            "My Report (final).pdf"
        );
        assert_eq!(download_name(u, Some("../../evil.exe")), "evil.exe");
        assert_eq!(download_name(u, Some("..\\..\\evil.bat")), "evil.bat");
        assert_eq!(
            download_name(u, Some("a<b>c:d\"e|f?g*h.txt")),
            "a_b_c_d_e_f_g_h.txt"
        );
        assert_eq!(download_name(u, Some("a\tb.txt")), "a_b.txt");
        assert_eq!(download_name(u, Some("file.txt...   ")), "file.txt");
        assert_eq!(download_name(u, Some("CON.txt")), "_CON.txt");
        assert_eq!(download_name(u, Some("nul")), "_nul");
        assert_eq!(download_name(u, Some(".hidden")), ".hidden");
        assert_eq!(download_name(u, Some("...")), "download");
        assert_eq!(
            download_name("https://example.com/a.zip", Some("")),
            "a.zip"
        );
        assert_eq!(
            download_name("https://example.com/a.zip", Some("   ")),
            "a.zip"
        );
    }

    #[test]
    fn download_name_caps_at_255_preserving_extension() {
        let long = format!("{}.zip", "a".repeat(300));
        let name = download_name("https://example.com/x", Some(&long));
        assert_eq!(name.len(), 255);
        assert!(name.ends_with(".zip"));
        assert!(name[..251].bytes().all(|b| b == b'a'));
    }

    #[test]
    fn download_dangerous_and_partial() {
        assert!(is_dangerous("setup.EXE"));
        assert!(is_dangerous("installer.msi"));
        assert!(!is_dangerous("notes.pdf"));
        assert!(!is_dangerous("noext"));
        assert!(!is_dangerous(".hidden"));
        assert_eq!(partial_name("a.txt"), "a.txt.crdownload");
    }

    #[test]
    fn download_dedup_never_overwrites() {
        use std::collections::HashSet;
        let existing: HashSet<&str> = HashSet::from(["a.txt", "a (1).txt", "download"]);
        assert_eq!(dedup_name("a.txt", |n| existing.contains(n)), "a (2).txt");
        assert_eq!(
            dedup_name("download", |n| existing.contains(n)),
            "download (1)"
        );
        assert_eq!(dedup_name("free.zip", |n| existing.contains(n)), "free.zip");
    }

    fn bundled(url: &str) -> Result<bool, ()> {
        let none = super::engine_from_texts(&[]);
        super::blocked_governed(url, &none, true, &[], Some(url), "other")
    }

    fn allowed(text: &str, url: &str) -> bool {
        let engine = super::engine_from_texts(&[text]);
        super::blocked_governed(url, &engine, true, &[], Some(url), "other") == Ok(false)
    }

    #[test]
    fn governed_blocker_off_allows_and_shields_down_beats_bundled() {
        let none = super::engine_from_texts(&[]);
        let tracker = "https://www.google-analytics.com/analytics.js";
        // Master blocker off allows even a bundled tracker.
        assert_eq!(
            super::blocked_governed(tracker, &none, false, &[], None, "other"),
            Ok(false)
        );
        // Shields down for the same host beats the bundled list.
        let off = ["google-analytics.com".to_string()];
        assert_eq!(
            super::blocked_governed(tracker, &none, true, &off, None, "other"),
            Ok(false)
        );
        // Shields down for a DIFFERENT host does not unblock it.
        let other = ["example.com".to_string()];
        assert_eq!(
            super::blocked_governed(tracker, &none, true, &other, None, "other"),
            Ok(true)
        );
    }

    #[test]
    fn governed_origin_shields_down_allows_cross_host_request() {
        // Referer-attributed HTTP request: tracker on a shields-down page
        // is allowed; the same tracker on a shields-up page is not.
        let none = super::engine_from_texts(&[]);
        let off = ["news.site".to_string()];
        assert_eq!(
            super::blocked_governed(
                "https://www.google-analytics.com/a.js",
                &none,
                true,
                &off,
                Some("https://news.site/story"),
                "script",
            ),
            Ok(false)
        );
        assert_eq!(
            super::blocked_governed(
                "https://www.google-analytics.com/a.js",
                &none,
                true,
                &off,
                Some("https://other.site/"),
                "script",
            ),
            Ok(true)
        );
    }

    #[test]
    fn governed_malformed_errors_even_when_blocker_off() {
        let none = super::engine_from_texts(&[]);
        assert_eq!(
            super::blocked_governed("not-a-url", &none, false, &[], None, "other"),
            Err(())
        );
    }

    #[test]
    fn governed_third_party_and_important_semantics() {
        // Empty source counts as third-party in the engine (the CONNECT
        // case); an explicit same-host source is first-party.
        let tp = super::engine_from_texts(&["||tracker.example^$third-party\n"]);
        let url = "https://tracker.example/x";
        assert_eq!(
            super::blocked_governed(url, &tp, true, &[], None, "other"),
            Ok(true)
        );
        assert_eq!(
            super::blocked_governed(url, &tp, true, &[], Some(url), "other"),
            Ok(false)
        );
        assert_eq!(
            super::blocked_governed(url, &tp, true, &[], Some("https://news.site/"), "other"),
            Ok(true)
        );
        // $important block beats a plain exception.
        let imp = super::engine_from_texts(&["@@||ads.example^\n||ads.example^$important\n"]);
        assert_eq!(
            super::blocked_governed("https://ads.example/x", &imp, true, &[], None, "other"),
            Ok(true)
        );
    }

    #[test]
    fn filter_parse_counts_rules_skips_and_ignores_comments() {
        let text = "! comment\n[Adblock Plus 2.0]\n||ok.example^\n||opts.example^$third-party\n/regex-rule/\nexample.com##.ad\n0.0.0.0 hosts.example\n";
        let (_set, counts) = FilterSet::parse(text);
        assert_eq!(
            counts,
            super::RuleCounts {
                rules: 1,
                skipped: 4
            }
        );
    }

    #[test]
    fn filter_host_anchor_matches_domain_and_subdomains_only() {
        let rules = "||ads.example.com^\n";
        assert!(!allowed(rules, "http://ads.example.com/banner.png"));
        assert!(!allowed(rules, "https://cdn.ads.example.com/x.js"));
        assert!(allowed(rules, "http://example.com.evil.net/"));
        assert!(allowed(rules, "http://notads.example.com/"));
    }

    #[test]
    fn filter_separator_matches_slash_and_end_of_url() {
        let rules = "||ads.example.com^\n";
        assert!(!allowed(rules, "http://ads.example.com"));
        assert!(!allowed(rules, "http://ads.example.com/path"));
        assert!(allowed(rules, "http://ads.example.com.evil/"));
    }

    #[test]
    fn filter_wildcard_and_anchors_are_exact() {
        let rules = "|http://exact.example/ad|\n";
        assert!(!allowed(rules, "http://exact.example/ad"));
        assert!(allowed(rules, "http://exact.example/ad/more"));
        assert!(allowed(rules, "http://exact.example/ad?x=1"));

        let glob = "||example.com/ads/*/banner\n";
        assert!(!allowed(glob, "http://example.com/ads/123/banner"));
        assert!(!allowed(glob, "http://example.com/ads/a/b/banner"));
        assert!(allowed(glob, "http://example.com/ads/123/other"));
    }

    #[test]
    fn filter_exception_allows_and_bundled_list_stays_absolute() {
        let rules = "||example.com^\n@@||example.com/ok/*\n";
        assert!(!allowed(rules, "http://example.com/ad"));
        assert!(allowed(rules, "http://example.com/ok/page"));

        let exception = "||google-analytics.com^\n@@||google-analytics.com^\n";
        let engine = super::engine_from_texts(&[exception]);
        assert_eq!(
            super::blocked_governed(
                "https://www.google-analytics.com/analytics.js",
                &engine,
                true,
                &[],
                Some("https://www.google-analytics.com/analytics.js"),
                "other",
            ),
            Ok(true)
        );
    }

    #[test]
    fn filter_plain_substring_and_case_insensitive() {
        let rules = "banner-ad.\n";
        assert!(!allowed(
            rules,
            "http://static.example.org/img/banner-ad.png"
        ));
        assert!(allowed(rules, "http://static.example.org/img/other.png"));

        let upper = "||ADS.Example.COM^\n";
        assert!(!allowed(upper, "http://ads.example.com/x"));
        assert!(!allowed("||ads.example.com^\n", "http://ADS.EXAMPLE.COM/x"));
    }

    #[test]
    fn filter_options_and_regex_apply_in_engine() {
        // $third-party does not fire for a first-party (self-source) request.
        assert!(allowed(
            "||tracker.example^$third-party\n",
            "https://tracker.example/x"
        ));
        // Regex rules are supported by the engine (full-regex-handling).
        assert!(!allowed("/tracker\\.example/", "https://tracker.example/x"));
    }

    #[test]
    fn filter_host_anchor_requires_a_dot_boundary() {
        let rules = "||example.com^\n";
        assert!(allowed(rules, "http://notexample.com/"));
        assert!(allowed(rules, "http://example.company/"));
        assert!(!allowed(rules, "http://sub.example.com/"));
    }

    #[test]
    fn filter_skips_hosts_entries_and_leftover_anchors() {
        let (_, counts) =
            FilterSet::parse("0.0.0.0 hosts.example\n||a.example||\n# comment\n##.ad\n");
        assert_eq!(
            counts,
            super::RuleCounts {
                rules: 0,
                skipped: 3
            }
        );
    }

    #[test]
    fn cosmetic_url_specific_hide_rule_becomes_css() {
        let engine = super::engine_from_texts(&["example.com##.adslot\n"]);
        let got = super::url_cosmetic(&engine, "https://example.com/page");
        assert!(
            got.css.contains(".adslot{display: none !important}"),
            "{}",
            got.css
        );
        assert_eq!(got.rules, 1);
        assert!(!got.generichide);
        let other = super::url_cosmetic(&engine, "https://other.example/page");
        assert!(other.css.is_empty(), "{}", other.css);
    }

    #[test]
    fn cosmetic_procedural_style_rule_becomes_css() {
        let engine =
            super::engine_from_texts(&["example.com##.styled:style(color: rgb(1, 2, 3))\n"]);
        let got = super::url_cosmetic(&engine, "https://example.com/page");
        assert!(
            got.css.contains(".styled{") && got.css.contains("color:"),
            "{}",
            got.css
        );
    }

    #[test]
    fn cosmetic_generichide_keeps_specific_rules() {
        let engine = super::engine_from_texts(&["example.com##.x\n@@||example.com^$generichide\n"]);
        let got = super::url_cosmetic(&engine, "https://example.com/page");
        assert!(got.generichide);
        assert!(
            got.css.contains(".x{display: none !important}"),
            "{}",
            got.css
        );
    }

    #[test]
    fn generic_cosmetic_css_hides_listed_class_unless_excepted() {
        let engine = super::engine_from_texts(&["##.pubad\n"]);
        let res = super::url_cosmetic(&engine, "https://example.com/page");
        let (css, rules) =
            super::generic_cosmetic_css(&engine, &["pubad".to_string()], &[], &res.exceptions);
        assert!(css.contains(".pubad{display: none !important}"), "{css}");
        assert_eq!(rules, 1);
        assert_eq!(res.rules, 0);

        let engine = super::engine_from_texts(&["##.pubad\nexample.com#@#.pubad\n"]);
        let res = super::url_cosmetic(&engine, "https://example.com/page");
        let (css, rules) =
            super::generic_cosmetic_css(&engine, &["pubad".to_string()], &[], &res.exceptions);
        assert!(!css.contains(".pubad"), "{css}");
        assert_eq!(rules, 0);
    }

    #[test]
    fn decide_blocked_reports_which_layer_blocked() {
        let engine = super::engine_from_texts(&["||ads.example^\n"]);
        // Bundled 16-domain list wins before the engine.
        assert_eq!(
            super::decide_blocked(
                "https://www.google-analytics.com/a.js",
                &engine,
                true,
                &[],
                None,
                "script"
            ),
            Ok(Some(super::BlockSource::Bundled))
        );
        // Engine-only match reports the filter-list layer.
        assert_eq!(
            super::decide_blocked(
                "https://ads.example/banner.js",
                &engine,
                true,
                &[],
                Some("https://news.example/"),
                "script"
            ),
            Ok(Some(super::BlockSource::FilterList))
        );
        // Allowed: a $third-party rule does not fire first-party.
        let tp = super::engine_from_texts(&["||ads.example^$third-party\n"]);
        assert_eq!(
            super::decide_blocked(
                "https://ads.example/banner.js",
                &tp,
                true,
                &[],
                Some("https://ads.example/banner.js"),
                "script"
            ),
            Ok(None)
        );
        assert_eq!(
            super::decide_blocked(
                "https://ads.example/banner.js",
                &engine,
                false,
                &[],
                None,
                "script"
            ),
            Ok(None)
        );
        let off = ["news.example".to_string()];
        assert_eq!(
            super::decide_blocked(
                "https://ads.example/banner.js",
                &engine,
                true,
                &off,
                Some("https://news.example/"),
                "script"
            ),
            Ok(None)
        );
    }

    #[test]
    fn cosmetic_selector_guard_rejects_breakout_chars() {
        assert!(super::css_selector_ok(".adslot"));
        assert!(!super::css_selector_ok(".a{color:red}"));
        assert!(!super::css_selector_ok(".a</style>"));
    }

    fn bm(title: &str, url: &str, ts: i64) -> crate::store::Bookmark {
        crate::store::Bookmark {
            title: title.to_string(),
            url: url.to_string(),
            ts,
        }
    }

    fn hist(url: &str, title: &str, ts: i64) -> crate::store::HistoryEntry {
        crate::store::HistoryEntry {
            url: url.to_string(),
            title: title.to_string(),
            ts,
        }
    }

    #[test]
    fn suggestions_rank_prefix_then_url_then_title() {
        let bookmarks = vec![bm("Example", "https://example.com/", 100)];
        let history = vec![
            hist("https://sub.example.com/page", "Example Site", 200),
            hist("https://other.org/", "My Example Title", 300),
        ];
        let got = super::suggestions(&bookmarks, &history, "example", 10);
        let urls: Vec<&str> = got.iter().map(|s| s.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://example.com/",
                "https://sub.example.com/page",
                "https://other.org/"
            ]
        );
        assert_eq!(got[0].kind, super::SuggestionKind::Bookmark);
        assert_eq!(got[2].kind, super::SuggestionKind::History);
    }

    #[test]
    fn suggestions_bookmark_wins_dedup_and_recency_breaks_ties() {
        let bookmarks = vec![bm("Docs", "https://example.com/docs", 100)];
        let history = vec![
            hist("https://example.com/docs", "Docs", 999),
            hist("https://news.example/a", "News A", 5),
            hist("https://news.example/b", "News B", 9),
        ];
        let got = super::suggestions(&bookmarks, &history, "example.com/docs", 10);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, super::SuggestionKind::Bookmark);

        let got = super::suggestions(&bookmarks, &history, "news", 10);
        assert_eq!(got.len(), 2);
        assert!(got[0].url.ends_with("/b"), "{}", got[0].url);
    }

    #[test]
    fn suggestions_case_insensitive_limited_and_empty_query() {
        let bookmarks = vec![bm("Example", "https://example.com/", 100)];
        let history = vec![hist("https://other.org/", "Other", 200)];
        let got = super::suggestions(&bookmarks, &history, "EXA", 10);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].url, "https://example.com/");

        let got = super::suggestions(&bookmarks, &history, "", 10);
        assert_eq!(got.len(), 2);
        // Equal quality: bookmark first, then the newer history entry.
        assert_eq!(got[0].kind, super::SuggestionKind::Bookmark);
        assert_eq!(got[1].url, "https://other.org/");

        let got = super::suggestions(&bookmarks, &history, "", 1);
        assert_eq!(got.len(), 1);

        let got = super::suggestions(&bookmarks, &history, "zzz-no-match", 10);
        assert!(got.is_empty());
    }

    #[test]
    fn suggest_remote_url_encodes_query() {
        assert_eq!(
            super::suggest_remote_url("rust lang"),
            "http://suggestqueries.google.com/complete/search?client=firefox&q=rust+lang"
        );
    }

    #[test]
    fn parse_suggest_response_extracts_completions() {
        let body = r#"["rust",["rustdesk","rust lang","rust gone"],[],{}]"#;
        assert_eq!(
            super::parse_suggest_response(body, 8),
            vec!["rustdesk", "rust lang", "rust gone"]
        );
        assert_eq!(super::parse_suggest_response(body, 2).len(), 2);
        assert!(super::parse_suggest_response("not json", 8).is_empty());
        assert!(super::parse_suggest_response(r#"{"x":1}"#, 8).is_empty());
        assert!(super::parse_suggest_response(r#"["q","not-an-array"]"#, 8).is_empty());
    }
}
