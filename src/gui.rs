//! RustBrave window: a tao window holding one chrome webview (tabs +
//! toolbar, light theme) over one content webview per tab, all rendered by
//! the system WebView2 engine via wry. No bundled browser engine.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use tao::dpi::LogicalSize as TaoLogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
#[cfg(windows)]
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Window, WindowBuilder, WindowId};
use wry::dpi::{PhysicalPosition, PhysicalSize};

use wry::{PageLoadEvent, ProxyConfig, ProxyEndpoint, Rect, WebView, WebViewBuilder};
#[cfg(windows)]
use wry::{WebViewBuilderExtWindows, WebViewExtWindows};

use crate::core;
use crate::favicon;
use crate::lists;
use crate::store::{Settings, Store};

const ZOOMS: [u32; 9] = [50, 67, 80, 90, 100, 110, 125, 150, 200];
const TABS_AND_TOOLBAR_H: f64 = 82.0;
const FIND_BAR_H: f64 = 36.0;
const HISTORY_PANEL_H: f64 = 320.0;
const DL_PANEL_H: f64 = 320.0;
const SHIELDS_PANEL_H: f64 = 384.0;

const LOGO_PNG: &[u8] = include_bytes!("../assets/logo-256.png");
const LOGO_RGBA: &[u8] = include_bytes!("../assets/logo-64.rgba");

/// The RustBrave lion logo as a data URL, for the new-tab page and the
/// settings About section. Computed once; `favicon::base64_encode` is
/// the same encoder used for site favicons.
fn logo_data_uri() -> &'static str {
    static URI: OnceLock<String> = OnceLock::new();
    URI.get_or_init(|| format!("data:image/png;base64,{}", favicon::base64_encode(LOGO_PNG)))
}

/// Title-bar/taskbar icon from the embedded 64x64 RGBA logo.
fn window_icon() -> Option<tao::window::Icon> {
    tao::window::Icon::from_rgba(LOGO_RGBA.to_vec(), 64, 64).ok()
}

#[derive(Clone, Copy)]
enum Source {
    Chrome,
    Tab(u64),
    Panel,
}

#[derive(Clone)]
enum UserEvent {
    Ipc {
        from: Source,
        msg: String,
    },
    Navigated {
        tab: u64,
        url: String,
    },
    PageLoad {
        tab: u64,
        started: bool,
    },
    DownloadStarted {
        partial: PathBuf,
    },
    DownloadCompleted {
        partial: PathBuf,
    },
    DownloadFailed {
        url: String,
    },
    /// Create the popup webview on the next loop tick (WebView2 rejects
    /// controller creation on a just-created window: 0x8007139F).
    MakePanelView,
    /// Opt-in remote suggestions fetched off-thread for `query`.
    RemoteSuggestions {
        tab: Option<u64>,
        query: String,
        items: Vec<String>,
    },
    /// Background filter-list update finished: (list name, human
    /// result, success) per attempted list.
    FilterListsUpdated {
        results: Vec<(String, String, bool)>,
    },
    /// Browser-side favicon fetch stored an icon for `host`;
    /// `uri` is its data URL for the in-memory tab-strip map.
    FaviconStored {
        host: String,
        uri: String,
    },
    /// A page asked for a new window (`window.open`, `target=_blank`).
    /// The native popup is refused and the URL opens as a managed tab
    /// instead.
    OpenInNewTab {
        url: String,
    },
}

/// Which floating panel the popup window is currently showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelKind {
    History,
    Downloads,
    Shields,
    Media,
    Suggest,
}

/// Playback state reported by the injected page script (`media` IPC).
#[derive(Clone, Default, Debug, PartialEq, Eq)]
struct MediaState {
    playing: bool,
    muted: bool,
    volume: u8,
    title: String,
}

impl MediaState {
    fn parse(json: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(json).ok()?;
        let flag = |k: &str| {
            value
                .get(k)
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0)
                != 0
        };
        let volume = value
            .get("v")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
            .clamp(0, 100) as u8;
        Some(Self {
            playing: flag("p"),
            muted: flag("m"),
            volume,
            title: value
                .get("t")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
    }
}

struct Tab {
    id: u64,
    view: Option<WebView>,
    title: String,
    url: String,
    is_newtab: bool,
    is_settings: bool,
    is_incognito: bool,
    zoom_idx: usize,
    loading: bool,
    media: MediaState,
    media_seen: bool,
    /// Verified network blocks attributed to this tab (navigation
    /// refusals + WebView2 interceptions + same-page HTTP proxy
    /// blocks). Reset on each top-level navigation. Never fed by
    /// page-guessed counters.
    net_blocked: u64,
    /// YouTube `adPlacements` deletions actually performed by the
    /// page script for this tab's current page.
    yt_strips: u64,
    /// Cosmetic stylesheet rules currently installed for this page.
    cosmetic_rules: u32,
    /// Page script exception count reported by the injected script
    /// (diagnostics only; message content is never collected).
    js_errors: u64,
    /// Unix seconds of the last top-level navigation; used to scope
    /// proxy events (which know the page origin but not the tab)
    /// to the current page.
    nav_ts: u64,
    /// Live URL cell shared with this tab's WebView2 request filter
    /// (the initiating origin for its requests). `None` on
    /// non-Windows builds where native interception is unavailable.
    url_cell: Option<Arc<Mutex<String>>>,
    /// WebResourceRequested registration token (removed on close).
    wv_token: Option<i64>,
}

impl Tab {
    fn display_title(&self) -> String {
        let base = if self.is_settings {
            "Settings".to_string()
        } else if !self.title.is_empty() {
            self.title.clone()
        } else if self.is_newtab || self.url.is_empty() {
            "New Tab".to_string()
        } else {
            self.url.clone()
        };
        if self.is_incognito {
            format!("Incognito: {base}")
        } else {
            base
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DlStatus {
    Downloading,
    Complete,
    Held,
    Failed,
}

#[derive(Clone)]
struct SharedDownload {
    final_name: String,
    url: String,
    dangerous: bool,
    status: DlStatus,
}

type SharedDownloads = Arc<Mutex<HashMap<PathBuf, SharedDownload>>>;

struct DownloadItem {
    id: u64,
    partial: PathBuf,
    final_name: String,
    url: String,
    status: DlStatus,
}

struct App {
    window: Option<Window>,
    chrome: Option<WebView>,
    /// Owns the stable WebView2 data directory for the whole process.
    /// Must outlive every webview built from it.
    web_context: Option<wry::WebContext>,
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    phys_size: (f64, f64),
    scale: f64,
    proxy: EventLoopProxy<UserEvent>,
    store: Store,
    adblock_engine: crate::core::SharedEngine,
    proxy_port: Option<u16>,
    shared_block: crate::proxy::SharedBlock,
    find_visible: bool,
    find_text: String,
    history_open: bool,
    downloads_open: bool,
    shields_open: bool,
    media_open: bool,
    settings_engine: core::SearchEngine,
    settings_theme: String,
    suggest_remote: bool,
    theme: &'static str,
    favicons: HashMap<String, String>,
    /// Last browser-side favicon fetch attempt per keyed host
    /// (unix secs); failed hosts are not refetched within the hour.
    fav_attempts: HashMap<String, u64>,
    downloads: Vec<DownloadItem>,
    next_dl_id: u64,
    shared_downloads: SharedDownloads,
    debug: bool,
    /// Floating-panel popup (created lazily on first open; None = the
    /// panels fall back to in-chrome strips).
    panel_window: Option<Window>,
    panel_view: Option<WebView>,
    panel_id: Option<WindowId>,
    main_id: Option<WindowId>,
    panel_shown: Option<PanelKind>,
    /// Popup creation ultimately failed; panels use the in-chrome fallback.
    panel_failed: bool,
    panel_init_queued: bool,
    /// Address-bar suggestion dropdown showing in the popup.
    suggest_open: bool,
    suggest_items: usize,
    suggest_query: String,
    /// Last address-bar suggest payload, replayed when the popup webview
    /// finishes creating after the first suggest request.
    suggest_payload: Option<String>,
    /// A background filter-list update is running.
    lists_updating: bool,
    /// Physical (x, y, w, h) measured from the address bar by chrome JS.
    suggest_rect: Option<(i32, i32, u32, u32)>,
    target: Option<EventLoopWindowTarget<UserEvent>>,
}

pub fn launch() -> u8 {
    let mut builder = EventLoopBuilder::<UserEvent>::with_user_event();
    let event_loop = builder.build();
    let proxy = event_loop.create_proxy();
    let settings = Settings::load_default();
    lists::seed_bundled();
    let adblock_engine = Arc::new(Mutex::new(lists::load_engine()));
    let shared_block = crate::proxy::new_shared(
        crate::store::blocker_of(&settings),
        settings.shields_off.clone(),
        settings.blocked_total,
    );
    let proxy_port = start_filter_proxy(&adblock_engine, &shared_block);
    let settings = Settings::load_default();
    let settings_theme = crate::store::theme_of(&settings).to_string();
    let theme = resolve_theme(&settings_theme);
    let mut app = App {
        window: None,
        chrome: None,
        web_context: None,
        tabs: Vec::new(),
        active: 0,
        next_id: 1,
        phys_size: (1600.0, 1000.0),
        scale: 1.25,
        proxy,
        store: Store::load_default(),
        adblock_engine,
        proxy_port,
        shared_block,
        find_visible: false,
        find_text: String::new(),
        history_open: false,
        downloads_open: false,
        shields_open: false,
        media_open: false,
        settings_engine: core::engine_or_google(&settings.search_engine),
        settings_theme,
        suggest_remote: settings.suggest_remote,
        theme,
        favicons: favicon::load_cache_map().into_iter().collect(),
        fav_attempts: HashMap::new(),
        downloads: Vec::new(),
        next_dl_id: 1,
        shared_downloads: Arc::new(Mutex::new(HashMap::new())),
        debug: std::env::var_os("RUSTBRAVE_DEBUG").is_some(),
        panel_window: None,
        panel_view: None,
        panel_id: None,
        main_id: None,
        panel_shown: None,
        panel_failed: false,
        panel_init_queued: false,
        suggest_open: false,
        suggest_items: 0,
        suggest_query: String::new(),
        suggest_payload: None,
        lists_updating: false,
        suggest_rect: None,
        target: None,
    };
    if let Err(message) = app.init(&event_loop) {
        eprintln!("rustbrave: {message}");
        return 1;
    }
    app.new_tab(false);
    if app.tabs.is_empty() {
        eprintln!("rustbrave: could not create the first tab (is the WebView2 Runtime installed?)");
        return 1;
    }
    // Optional startup URL (smoke tests / deep-linking): resolved
    // through the normal address-bar rules.
    if let Ok(start) = std::env::var("RUSTBRAVE_START_URL")
        && !start.trim().is_empty()
    {
        app.navigate_active(start);
    }
    // Background filter-list maintenance: install/refresh the
    // catalogued lists when due (missing full lists replace the
    // bundled starters; stale lists refresh per their ! Expires).
    app.spawn_list_update(false);
    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(user_event) => {
                if app.handle_user_event(user_event) {
                    app.flush_block_total();
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::WindowEvent {
                window_id, event, ..
            } => match event {
                WindowEvent::Resized(size) => {
                    if Some(window_id) == app.panel_id {
                        app.on_panel_resized(size.width, size.height);
                    } else if Some(window_id) == app.main_id {
                        app.on_resize(size.width, size.height);
                    }
                }
                WindowEvent::CloseRequested => {
                    if Some(window_id) == app.panel_id {
                        app.on_panel_close_requested();
                    } else if Some(window_id) == app.main_id {
                        app.flush_block_total();
                        *control_flow = ControlFlow::Exit;
                    }
                }
                WindowEvent::Moved(_) => {
                    if Some(window_id) == app.main_id {
                        app.sync_panel();
                    }
                }
                WindowEvent::KeyboardInput { event: key, .. } => {
                    // Esc dismissal at the window level too: keystrokes can
                    // land on the popup window frame instead of its webview.
                    if Some(window_id) == app.panel_id
                        && key.state == tao::event::ElementState::Pressed
                        && key.physical_key == tao::keyboard::KeyCode::Escape
                    {
                        app.on_panel_close_requested();
                        app.refocus_chrome();
                    }
                }
                _ => {}
            },
            _ => {}
        }
    })
}

impl App {
    fn init(&mut self, target: &EventLoopWindowTarget<UserEvent>) -> Result<(), String> {
        self.target = Some(target.clone());
        let window = WindowBuilder::new()
            .with_title("RustBrave")
            .with_window_icon(window_icon())
            .with_inner_size(TaoLogicalSize::new(1280.0, 800.0))
            .with_min_inner_size(TaoLogicalSize::new(640.0, 420.0))
            .build(target)
            .map_err(|e| format!("could not create window: {e}"))?;
        self.main_id = Some(window.id());
        let inner = window.inner_size();
        self.phys_size = (f64::from(inner.width), f64::from(inner.height));
        self.scale = window.scale_factor();
        // One stable WebView2 profile for the whole process, kept in
        // the app data tree so updates, reinstalls and even a rebuilt
        // dev binary reuse the same cookies instead of starting a new
        // profile next to each new executable. Runs before the first
        // webview exists, so a legacy EXE-adjacent folder can still be
        // moved without contention.
        if let Some((old, new)) = crate::store::migrate_webview_profile() {
            self.log(&format!(
                "webview profile migrated: {} -> {}",
                old.display(),
                new.display()
            ));
        }
        self.web_context = Some(wry::WebContext::new(Some(crate::store::webview_data_dir())));
        let chrome_h = self.chrome_h_phys();
        let (phys_w, _) = self.phys_size;
        let Some(context) = self.web_context.as_mut() else {
            return Err("web context unavailable".into());
        };
        let proxy = self.proxy.clone();
        let nw_proxy = self.proxy.clone();
        let mut chrome_builder = WebViewBuilder::new_with_web_context(context)
            .with_html(CHROME_HTML)
            .with_bounds(rect(0.0, 0.0, phys_w, chrome_h))
            .with_ipc_handler(move |req| {
                let _ = proxy.send_event(UserEvent::Ipc {
                    from: Source::Chrome,
                    msg: req.body().clone(),
                });
            })
            .with_new_window_req_handler(move |url, _features| {
                if url.starts_with("https://") || url.starts_with("http://") {
                    let _ = nw_proxy.send_event(UserEvent::OpenInNewTab { url });
                }
                wry::NewWindowResponse::Deny
            });
        // The first WebView2 environment in the process fixes the shared
        // browser process arguments, so the chrome view must carry the same
        // proxy setting as the tabs or the tabs' setting would be ignored.
        if let Some(port) = self.proxy_port {
            chrome_builder = chrome_builder.with_proxy_config(proxy_config(port));
        }
        let chrome = chrome_builder.build_as_child(&window).map_err(|e| {
            format!("could not create browser view (is the WebView2 Runtime installed?): {e}")
        })?;
        // Profile-wide native interception for service/shared-worker
        // requests (raised on one webview per profile): this chrome
        // registration handles only non-document source kinds; the
        // per-tab handlers own document-sourced requests.
        #[cfg(windows)]
        {
            crate::webview2_filter::register(
                &chrome,
                self.adblock_engine.clone(),
                self.shared_block.clone(),
                None,
                None,
                true,
            );
        }
        self.window = Some(window);
        self.chrome = Some(chrome);
        Ok(())
    }

    fn log(&self, message: &str) {
        if self.debug {
            eprintln!("[rustbrave] {message}");
        }
    }

    fn chrome_h(&self) -> f64 {
        // Panels float in a native popup window and never consume chrome
        // height (opening one must not move the page). Only when the popup
        // could not be created do they fall back to in-chrome strips.
        let in_chrome = self.panel_failed;
        TABS_AND_TOOLBAR_H
            + if self.find_visible { FIND_BAR_H } else { 0.0 }
            + if in_chrome && self.history_open {
                HISTORY_PANEL_H
            } else {
                0.0
            }
            + if in_chrome && self.downloads_open {
                DL_PANEL_H
            } else {
                0.0
            }
            + if in_chrome && self.shields_open {
                SHIELDS_PANEL_H
            } else {
                0.0
            }
            + if in_chrome && self.media_open {
                let rows = self.tabs.iter().filter(|t| t.media_seen).count() as f64;
                30.0 + rows * 47.0
            } else {
                0.0
            }
    }

    fn chrome_h_phys(&self) -> f64 {
        self.chrome_h() * self.scale
    }

    fn on_resize(&mut self, phys_w: u32, phys_h: u32) {
        let scale = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
        self.log(&format!("resize phys={phys_w}x{phys_h} scale={scale}"));
        self.scale = scale;
        self.phys_size = (f64::from(phys_w), f64::from(phys_h));
        self.layout();
        self.sync_panel();
    }

    fn layout(&self) {
        let (w, h) = self.phys_size;
        let chrome_h = self.chrome_h_phys();
        if let Some(chrome) = &self.chrome {
            let _ = chrome.set_bounds(rect(0.0, 0.0, w, chrome_h));
        }
        for tab in &self.tabs {
            if let Some(view) = &tab.view {
                let _ = view.set_bounds(rect(0.0, chrome_h, w, (h - chrome_h).max(0.0)));
            }
        }
        if self.debug {
            let chrome_b = self
                .chrome
                .as_ref()
                .map_or("none".to_string(), |c| format!("{:?}", c.bounds()));
            let active_b = self
                .active_tab()
                .and_then(|t| t.view.as_ref())
                .map_or("none".to_string(), |v| format!("{:?}", v.bounds()));
            self.log(&format!(
                "layout phys={w}x{h} scale={} chrome_bounds={chrome_b} active_bounds={active_b}",
                self.scale
            ));
        }
    }

    fn apply_visibility(&self) {
        for (i, tab) in self.tabs.iter().enumerate() {
            if let Some(view) = &tab.view {
                let _ = view.set_visible(i == self.active);
            }
        }
    }

    /// Which panel the popup should show, if any. Toggles already enforce
    /// exclusivity except shields-vs-history/downloads, so this priority
    /// order is the deterministic tiebreak. Shields/media additionally
    /// require their context to exist (an active-tab host / any media
    /// tab), matching what the in-chrome panels could render.
    fn panel_kind(&self) -> Option<PanelKind> {
        if self.panel_failed {
            return None;
        }
        if self.suggest_open {
            return Some(PanelKind::Suggest);
        }
        if self.history_open {
            return Some(PanelKind::History);
        }
        if self.downloads_open {
            return Some(PanelKind::Downloads);
        }
        if self.shields_open
            && self
                .active_tab()
                .is_some_and(|t| !favicon::keyed_host(&t.url).is_empty())
        {
            return Some(PanelKind::Shields);
        }
        if self.media_open && self.tabs.iter().any(|t| t.media_seen) {
            return Some(PanelKind::Media);
        }
        None
    }

    fn close_all_panels(&mut self) {
        self.history_open = false;
        self.downloads_open = false;
        self.shields_open = false;
        self.media_open = false;
        self.suggest_open = false;
    }

    /// Create the reusable popup window + webview on first use. Returns
    /// false when creation fails; callers then keep the in-chrome fallback
    /// (`panel_view` stays None and `chrome_h` reserves strip height).
    #[cfg(windows)]
    fn ensure_panel_window(&mut self) -> bool {
        if self.panel_failed {
            return false;
        }
        if self.panel_view.is_some() {
            return true;
        }
        if self.panel_window.is_some() {
            self.queue_panel_view();
            return true;
        }
        let (Some(target), Some(owner)) = (&self.target, &self.window) else {
            return false;
        };
        let owner_hwnd = owner.hwnd();
        match WindowBuilder::new()
            .with_title("RustBrave panel")
            .with_visible(false)
            .with_decorations(false)
            .with_resizable(false)
            .with_skip_taskbar(true)
            .with_owner_window(owner_hwnd)
            .with_inner_size(tao::dpi::PhysicalSize::new(640, 320))
            .build(target)
        {
            Ok(pwin) => {
                self.panel_id = Some(pwin.id());
                self.panel_window = Some(pwin);
                self.queue_panel_view();
                true
            }
            Err(e) => {
                self.log(&format!("panel window creation failed: {e}"));
                self.panel_failed = true;
                false
            }
        }
    }

    fn queue_panel_view(&mut self) {
        if !self.panel_init_queued && self.panel_view.is_none() && !self.panel_failed {
            self.panel_init_queued = true;
            let _ = self.proxy.send_event(UserEvent::MakePanelView);
        }
    }

    /// Second half of popup creation, run on the next loop tick: WebView2
    /// rejects controller creation on a just-created window in the same
    /// call stack (0x8007139F), but accepts it once the loop has pumped.
    fn make_panel_view(&mut self) {
        self.panel_init_queued = false;
        if self.panel_view.is_some() || self.panel_failed {
            return;
        }
        let Some(pwin) = self.panel_window.as_ref() else {
            self.panel_failed = true;
            return;
        };
        let proxy = self.proxy.clone();
        let mut panel_builder = WebViewBuilder::new()
            .with_html(PANEL_HTML)
            .with_bounds(rect(0.0, 0.0, 640.0, 320.0))
            .with_ipc_handler(move |req| {
                let _ = proxy.send_event(UserEvent::Ipc {
                    from: Source::Panel,
                    msg: req.body().clone(),
                });
            });
        // Share the chrome webview's environment: on Windows a second
        // environment in the same process is rejected (0x8007139F).
        #[cfg(windows)]
        if let Some(chrome) = &self.chrome {
            panel_builder = panel_builder.with_environment(chrome.environment());
        }
        let view = panel_builder.build_as_child(pwin);
        match view {
            Ok(view) => {
                self.panel_view = Some(view);
                self.refresh_chrome();
                if self.suggest_open
                    && let Some(payload) = &self.suggest_payload
                    && let Some(view) = &self.panel_view
                {
                    let _ =
                        view.evaluate_script(&format!("window.rbSugShow&&rbSugShow({payload});"));
                }
                self.sync_panel();
            }
            Err(e) => {
                self.log(&format!("panel webview creation failed: {e}"));
                self.panel_failed = true;
                self.layout();
                self.refresh_chrome();
            }
        }
    }

    #[cfg(not(windows))]
    fn ensure_panel_window(&mut self) -> bool {
        false
    }

    /// Physical (x, y, w, h) for a panel kind, anchored under the toolbar
    /// inside the main window's client area.
    fn panel_rect(&self, kind: PanelKind) -> Option<(i32, i32, u32, u32)> {
        let win = self.window.as_ref()?;
        let origin = win.inner_position().ok()?;
        let inner = win.inner_size();
        let s = self.scale;
        if kind == PanelKind::Suggest {
            if let Some(rect) = self.suggest_rect {
                return Some(rect);
            }
            let top = TABS_AND_TOOLBAR_H + if self.find_visible { FIND_BAR_H } else { 0.0 };
            let w = (f64::from(inner.width) - 390.0 * s).max(320.0 * s);
            return Some((
                (f64::from(origin.x) + 158.0 * s).round() as i32,
                (f64::from(origin.y) + (top + 4.0) * s).round() as i32,
                w.round() as u32,
                (330.0 * s).round() as u32,
            ));
        }
        let (w_log, h_log) = match kind {
            PanelKind::History | PanelKind::Downloads => (720.0, 320.0),
            PanelKind::Shields => (340.0, 384.0),
            PanelKind::Suggest => (720.0, 330.0),
            PanelKind::Media => {
                let rows = self.tabs.iter().filter(|t| t.media_seen).count() as f64;
                (340.0, (30.0 + rows * 47.0).max(120.0))
            }
        };
        let max_w = (f64::from(inner.width) - 16.0 * s).max(160.0 * s);
        let w = (w_log * s).min(max_w);
        let h = h_log * s;
        let margin = 8.0 * s;
        let x = match kind {
            PanelKind::History | PanelKind::Downloads | PanelKind::Suggest => {
                f64::from(origin.x) + margin
            }
            PanelKind::Shields | PanelKind::Media => {
                f64::from(origin.x) + f64::from(inner.width) - w - margin
            }
        };
        let top = TABS_AND_TOOLBAR_H + if self.find_visible { FIND_BAR_H } else { 0.0 };
        let y = f64::from(origin.y) + top * s + 4.0 * s;
        Some((
            x.round() as i32,
            y.round() as i32,
            w.round() as u32,
            h.round() as u32,
        ))
    }

    /// Show/hide/reposition the popup to match the panel booleans. Safe to
    /// call after every state change; no-ops in fallback mode.
    fn sync_panel(&mut self) {
        let theme = self.theme;
        let Some(win) = &self.panel_window else {
            return;
        };
        match self.panel_kind() {
            Some(kind) => {
                if let Some((x, y, w, h)) = self.panel_rect(kind) {
                    win.set_inner_size(tao::dpi::PhysicalSize::new(w, h));
                    win.set_outer_position(tao::dpi::PhysicalPosition::new(x, y));
                    if let Some(view) = &self.panel_view {
                        let _ = view.set_bounds(rect(0.0, 0.0, f64::from(w), f64::from(h)));
                    }
                }
                if let Some(view) = &self.panel_view {
                    let _ = view.evaluate_script(&format!(
                        "document.documentElement.dataset.theme={};",
                        js_json(&theme)
                    ));
                }
                if self.panel_shown != Some(kind) && self.panel_view.is_some() {
                    self.panel_shown = Some(kind);
                    self.log(&format!("panel show kind={kind:?}"));
                    let kind_name = match kind {
                        PanelKind::History => "history",
                        PanelKind::Downloads => "downloads",
                        PanelKind::Shields => "shields",
                        PanelKind::Media => "media",
                        PanelKind::Suggest => "suggest",
                    };
                    if let Some(view) = &self.panel_view {
                        let _ = view.evaluate_script(&format!(
                            "window.rbPanelKind&&rbPanelKind('{kind_name}');"
                        ));
                    }
                    if !win.is_visible() {
                        win.set_visible(true);
                    }
                    // Panels take focus; the suggestion dropdown must not
                    // (the address bar keeps keyboard focus while typing,
                    // and its blur handler would hide the dropdown). Showing
                    // the owned popup activates it, so hand focus back.
                    if kind != PanelKind::Suggest {
                        win.set_focus();
                        if let Some(view) = &self.panel_view {
                            let _ = view.focus();
                        }
                    } else {
                        self.refocus_chrome();
                    }
                }
            }
            None => {
                self.panel_shown = None;
                if win.is_visible() {
                    win.set_visible(false);
                }
            }
        }
    }

    fn on_panel_close_requested(&mut self) {
        // The popup is chrome, not a document: closing it hides the panel
        // instead of exiting the app.
        self.close_all_panels();
        self.refresh_chrome();
        self.sync_panel();
    }

    fn on_panel_resized(&self, w: u32, h: u32) {
        if let Some(view) = &self.panel_view {
            let _ = view.set_bounds(rect(0.0, 0.0, f64::from(w), f64::from(h)));
        }
    }

    fn refocus_chrome(&self) {
        if let Some(win) = &self.window {
            win.set_focus();
        }
        if let Some(chrome) = &self.chrome {
            let _ = chrome.focus();
        }
    }

    fn tab(&self, id: u64) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    fn new_tab(&mut self, incognito: bool) {
        self.history_open = false;
        self.downloads_open = false;
        let id = self.next_id;
        self.next_id += 1;
        let (w, h) = self.phys_size;
        let chrome_h = self.chrome_h_phys();
        let bounds = (0.0, chrome_h, w, h);
        // Incognito new-tab pages show no bookmarks, shortcuts or
        // recent-site chips: the normal profile's lists must not leak
        // into a private context. The custom wallpaper is personal too,
        // so it is omitted there.
        let wallpaper = if incognito {
            None
        } else {
            wallpaper_data_url()
        };
        let html = if incognito {
            newtab_html(
                &Store::load(&PathBuf::from("")),
                self.theme,
                &HashMap::new(),
                true,
                None,
            )
        } else {
            newtab_html(
                &self.store,
                self.theme,
                &self.favicons,
                false,
                wallpaper.as_deref(),
            )
        };
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let Some(context) = self.web_context.as_mut() else {
            return;
        };
        let build = TabBuildCtx {
            proxy: self.proxy.clone(),
            downloads: self.shared_downloads.clone(),
            engine: self.adblock_engine.clone(),
            proxy_port: self.proxy_port,
            block: self.shared_block.clone(),
        };
        let (view, url_cell, wv_token) = match build_tab(
            context,
            window,
            &build,
            TabSpec {
                id,
                bounds,
                html,
                incognito,
            },
        ) {
            Ok(parts) => parts,
            Err(e) => {
                eprintln!("rustbrave: {e}");
                return;
            }
        };
        self.tabs.push(Tab {
            id,
            view: Some(view),
            title: String::new(),
            url: String::new(),
            is_newtab: true,
            is_settings: false,
            is_incognito: incognito,
            zoom_idx: 4,
            loading: false,
            media: MediaState::default(),
            media_seen: false,
            net_blocked: 0,
            yt_strips: 0,
            cosmetic_rules: 0,
            js_errors: 0,
            nav_ts: 0,
            url_cell: Some(url_cell),
            wv_token,
        });
        self.active = self.tabs.len() - 1;
        self.apply_visibility();
        self.layout();
        self.refresh_chrome();
        self.eval_chrome("if(window.rbFocusAddr)window.rbFocusAddr();");
        self.sync_panel();
    }

    /// Open (or switch to) the rustbrave://settings internal page.
    fn open_settings_tab(&mut self) {
        if let Some(idx) = self.tabs.iter().position(|t| t.is_settings) {
            self.switch_to(idx);
            return;
        }
        self.history_open = false;
        self.downloads_open = false;
        let id = self.next_id;
        self.next_id += 1;
        let (w, h) = self.phys_size;
        let chrome_h = self.chrome_h_phys();
        let bounds = (0.0, chrome_h, w, h);
        let html = settings_html(self, self.theme);
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let Some(context) = self.web_context.as_mut() else {
            return;
        };
        let build = TabBuildCtx {
            proxy: self.proxy.clone(),
            downloads: self.shared_downloads.clone(),
            engine: self.adblock_engine.clone(),
            proxy_port: self.proxy_port,
            block: self.shared_block.clone(),
        };
        let (view, url_cell, wv_token) = match build_tab(
            context,
            window,
            &build,
            TabSpec {
                id,
                bounds,
                html,
                incognito: false,
            },
        ) {
            Ok(parts) => parts,
            Err(e) => {
                eprintln!("rustbrave: {e}");
                return;
            }
        };
        self.tabs.push(Tab {
            id,
            view: Some(view),
            title: "Settings".to_string(),
            url: String::new(),
            is_newtab: false,
            is_settings: true,
            is_incognito: false,
            zoom_idx: 4,
            loading: false,
            media: MediaState::default(),
            media_seen: false,
            net_blocked: 0,
            yt_strips: 0,
            cosmetic_rules: 0,
            js_errors: 0,
            nav_ts: 0,
            url_cell: Some(url_cell),
            wv_token,
        });
        self.active = self.tabs.len() - 1;
        self.apply_visibility();
        self.layout();
        self.refresh_chrome();
        self.sync_panel();
    }

    fn switch_to(&mut self, idx: usize) {
        if idx >= self.tabs.len() || idx == self.active {
            return;
        }
        self.active = idx;
        self.apply_visibility();
        self.refresh_chrome();
        self.sync_panel();
    }

    /// Returns true when the last tab was closed and the app must exit.
    fn close_tab_at(&mut self, idx: usize) -> bool {
        if idx >= self.tabs.len() {
            return false;
        }
        #[cfg(windows)]
        if let Some(tab) = self.tabs.get(idx)
            && let (Some(view), Some(token)) = (&tab.view, tab.wv_token)
        {
            crate::webview2_filter::unregister(view, token);
        }
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            return true;
        }
        if idx < self.active {
            self.active -= 1;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        self.apply_visibility();
        self.refresh_chrome();
        self.sync_panel();
        false
    }

    fn navigate_active(&mut self, url: String) {
        self.history_open = false;
        self.layout();
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        tab.is_newtab = false;
        tab.is_settings = false;
        tab.url.clone_from(&url);
        let mut loaded = false;
        if let Some(view) = &tab.view {
            loaded = view.load_url(&url).is_ok();
        }
        // wry maps PageLoadEvent::Started to WebView2's ContentLoading, which does
        // not fire for every navigation (e.g. re-issued while one is in flight).
        // Mark loading immediately when we initiate a navigation; the Finished
        // event clears it, and on_page_load stays idempotent for real Started events.
        if loaded && !tab.loading {
            tab.loading = true;
        }
        self.refresh_chrome();
        self.sync_panel();
    }

    fn handle_user_event(&mut self, event: UserEvent) -> bool {
        match &event {
            UserEvent::Ipc { from, msg } => {
                let src = match from {
                    Source::Chrome => "chrome".to_string(),
                    Source::Tab(id) => format!("tab{id}"),
                    Source::Panel => "panel".to_string(),
                };
                self.log(&format!("ipc from={src} msg={:.160}", msg.trim()));
            }
            UserEvent::Navigated { tab, url } => {
                self.log(&format!("navigated tab={tab} url={url}"));
            }
            UserEvent::PageLoad { tab, started } => {
                self.log(&format!(
                    "page load tab={tab} {}",
                    if *started { "started" } else { "finished" }
                ));
            }
            UserEvent::DownloadStarted { partial } => {
                self.log(&format!("download started {}", partial.display()));
            }
            UserEvent::DownloadCompleted { partial } => {
                self.log(&format!("download completed {}", partial.display()));
            }
            UserEvent::DownloadFailed { url } => {
                self.log(&format!("download failed url={url}"));
            }
            UserEvent::MakePanelView => {
                self.log("panel webview init");
            }
            UserEvent::RemoteSuggestions { tab, query, items } => {
                self.log(&format!(
                    "remote suggestions tab={tab:?} q={query} n={}",
                    items.len()
                ));
            }
            UserEvent::FilterListsUpdated { results } => {
                self.log(&format!("filter lists updated n={}", results.len()));
            }
            UserEvent::FaviconStored { host, .. } => {
                self.log(&format!("favicon stored host={host}"));
            }
            UserEvent::OpenInNewTab { url } => {
                self.log(&format!("new window request url={url}"));
            }
        }
        match event {
            UserEvent::Navigated { tab, url } => {
                self.on_navigated(tab, &url);
                false
            }
            UserEvent::PageLoad { tab, started } => {
                self.on_page_load(tab, started);
                false
            }
            UserEvent::Ipc { from, msg } => self.on_ipc(from, &msg),
            UserEvent::DownloadStarted { partial } => {
                self.on_download_started(partial);
                false
            }
            UserEvent::DownloadCompleted { partial } => {
                self.on_download_completed(partial);
                false
            }
            UserEvent::DownloadFailed { url } => {
                self.on_download_failed(&url);
                false
            }
            UserEvent::MakePanelView => {
                self.make_panel_view();
                false
            }
            UserEvent::RemoteSuggestions { tab, query, items } => {
                self.apply_remote_suggestions(tab, &query, items);
                false
            }
            UserEvent::FilterListsUpdated { .. } => {
                self.lists_updating = false;
                // Rebuild the shared engine from disk and re-push
                // page state so new lists apply without a restart.
                *core::lock_engine(&self.adblock_engine) = lists::load_engine();
                self.repush_all_page_blocking();
                self.refresh_chrome();
                self.update_settings_pages();
                false
            }
            UserEvent::FaviconStored { host, uri } => {
                self.favicons.insert(host, uri);
                self.refresh_chrome();
                // A shortcut tile may have been waiting for this icon.
                self.refresh_newtabs();
                false
            }
            UserEvent::OpenInNewTab { url } => {
                // Only real web URLs become tabs: `about:blank` popups
                // and script/javascript schemes have no safe managed
                // equivalent, and silently opening them would be worse
                // than denying the popup.
                if url.starts_with("https://") || url.starts_with("http://") {
                    self.new_tab(false);
                    self.navigate_active(url);
                }
                false
            }
        }
    }

    fn on_navigated(&mut self, id: u64, url: &str) {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        let is_active = self.active_tab().is_some_and(|t| t.id == id);
        let (title, is_incognito) = match self.tabs.iter_mut().find(|t| t.id == id) {
            Some(tab) => {
                tab.url = url.to_string();
                if let Some(cell) = &tab.url_cell {
                    *cell.lock().unwrap_or_else(|p| p.into_inner()) = url.to_string();
                }
                tab.net_blocked = 0;
                tab.yt_strips = 0;
                tab.cosmetic_rules = 0;
                tab.js_errors = 0;
                tab.nav_ts = unix_secs();
                tab.is_newtab = false;
                // A settings tab that follows an external link is a
                // normal web tab from that point on: internal-page IPC
                // gates must not stay open to arbitrary page script.
                tab.is_settings = false;
                (tab.title.clone(), tab.is_incognito)
            }
            None => return,
        };
        self.apply_page_blocking(id, url);
        if core::should_record(is_incognito, url) {
            self.store.record_history(url, &title);
        }
        if self.debug
            && let Some(tab) = self.tabs.iter().find(|t| t.id == id)
            && let Some(view) = &tab.view
        {
            probe_viewport(view, "content");
        }
        if is_active {
            self.apply_zoom();
            self.refresh_chrome();
        }
    }

    fn on_page(&mut self, id: u64, payload: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
            return;
        };
        let url = value
            .get("u")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let title = value
            .get("t")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if !(url.starts_with("https://") || url.starts_with("http://")) || url.len() > 4096 {
            return;
        }
        let title: String = title.chars().take(512).collect();
        let is_active = self.active_tab().is_some_and(|t| t.id == id);
        let (changed, is_incognito) = match self.tabs.iter_mut().find(|t| t.id == id) {
            Some(tab) => {
                if tab.is_newtab {
                    return;
                }
                // The claimed URL comes from page script. Accept it
                // only for the origin the navigation handler already
                // put this tab on (that includes same-origin SPA
                // route changes); anything else is spoofed history /
                // address-bar poisoning and is ignored.
                if !tab.url.is_empty() && origin_of(&tab.url) != origin_of(url) && tab.url != url {
                    return;
                }
                let url_changed = tab.url != url;
                let title_changed = !title.is_empty() && tab.title != title;
                tab.url = url.to_string();
                if url_changed && let Some(cell) = &tab.url_cell {
                    *cell.lock().unwrap_or_else(|p| p.into_inner()) = url.to_string();
                }
                if title_changed {
                    tab.title = title.clone();
                }
                (url_changed || title_changed, tab.is_incognito)
            }
            None => return,
        };
        if !changed {
            return;
        }
        if core::should_record(is_incognito, url) {
            self.store.touch_title(url, &title);
        }
        if is_active {
            self.apply_zoom();
            self.refresh_chrome();
        }
    }

    fn on_page_load(&mut self, id: u64, started: bool) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        if tab.is_newtab || tab.is_settings {
            return;
        }
        if tab.loading == started {
            return;
        }
        tab.loading = started;
        let is_active = self.active_tab().is_some_and(|t| t.id == id);
        if is_active {
            self.refresh_chrome();
        }
    }

    fn on_download_started(&mut self, partial: PathBuf) {
        let record = with_shared(&self.shared_downloads, |map| map.get(&partial).cloned());
        let Some(rec) = record else {
            return;
        };
        if let Some(item) = self.downloads.iter_mut().find(|i| i.partial == partial) {
            item.final_name.clone_from(&rec.final_name);
            item.url.clone_from(&rec.url);
            item.status = rec.status;
        } else {
            let id = self.next_dl_id;
            self.next_dl_id += 1;
            self.downloads.push(DownloadItem {
                id,
                partial,
                final_name: rec.final_name,
                url: rec.url,
                status: rec.status,
            });
        }
        self.refresh_chrome();
    }

    fn on_download_completed(&mut self, partial: PathBuf) {
        let record = with_shared(&self.shared_downloads, |map| map.get(&partial).cloned());
        if let Some(item) = self.downloads.iter_mut().find(|i| i.partial == partial)
            && let Some(rec) = record
        {
            item.final_name = rec.final_name;
            item.status = rec.status;
        }
        self.refresh_chrome();
    }

    fn on_download_failed(&mut self, url: &str) {
        with_shared(&self.shared_downloads, |map| {
            for r in map.values_mut() {
                if r.url == url && r.status == DlStatus::Downloading {
                    r.status = DlStatus::Failed;
                }
            }
        });
        if let Some(item) = self
            .downloads
            .iter_mut()
            .find(|i| i.url == url && i.status == DlStatus::Downloading)
        {
            item.status = DlStatus::Failed;
        }
        self.refresh_chrome();
    }

    fn download_paths(&self, item: &DownloadItem) -> (PathBuf, PathBuf) {
        let dir = downloads_dir();
        (item.partial.clone(), dir.join(&item.final_name))
    }

    fn open_download(&self, id: u64, folder: bool) {
        let Some(item) = self.downloads.iter().find(|i| i.id == id) else {
            return;
        };
        let (partial, final_path) = self.download_paths(item);
        let target = if item.status == DlStatus::Complete {
            final_path
        } else {
            partial
        };
        if folder {
            open_folder_select(&target);
        } else {
            open_with_explorer(&target);
        }
    }

    fn keep_download(&mut self, id: u64) {
        let Some(pos) = self.downloads.iter().position(|i| i.id == id) else {
            return;
        };
        if self.downloads[pos].status != DlStatus::Held {
            return;
        }
        let partial = self.downloads[pos].partial.clone();
        let final_name = self.downloads[pos].final_name.clone();
        let dir = downloads_dir();
        match promote_file(&dir, &partial, &final_name) {
            Ok(dest) => {
                let fname = dest
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or(final_name);
                self.downloads[pos].status = DlStatus::Complete;
                self.downloads[pos].final_name.clone_from(&fname);
                with_shared(&self.shared_downloads, |map| {
                    if let Some(r) = map.get_mut(&partial) {
                        r.status = DlStatus::Complete;
                        r.final_name = fname;
                    }
                });
            }
            Err(_) => {
                self.downloads[pos].status = DlStatus::Failed;
                with_shared(&self.shared_downloads, |map| {
                    if let Some(r) = map.get_mut(&partial) {
                        r.status = DlStatus::Failed;
                    }
                });
            }
        }
        self.refresh_chrome();
    }

    fn discard_download(&mut self, id: u64) {
        if let Some(pos) = self.downloads.iter().position(|i| i.id == id) {
            let item = self.downloads.remove(pos);
            let _ = std::fs::remove_file(&item.partial);
            with_shared(&self.shared_downloads, |map| {
                map.remove(&item.partial);
            });
        }
        self.refresh_chrome();
    }

    fn clear_finished_downloads(&mut self) {
        let mut removed: Vec<PathBuf> = Vec::new();
        self.downloads.retain(|i| {
            let keep = matches!(i.status, DlStatus::Downloading | DlStatus::Held);
            if !keep {
                removed.push(i.partial.clone());
            }
            keep
        });
        with_shared(&self.shared_downloads, |map| {
            for p in &removed {
                map.remove(p);
            }
        });
        self.refresh_chrome();
    }

    fn on_ipc(&mut self, from: Source, msg: &str) -> bool {
        // Global bound: the largest legitimate payload is a cosmetic
        // sweep (~4096 names x 256 chars of JSON) or a favicon data
        // URL (700k). Anything bigger is dropped before parsing so a
        // hostile page cannot force unbounded UI-thread allocations.
        if msg.len() > 2_000_000 {
            return false;
        }
        let (cmd, rest) = msg.split_once('\t').map_or((msg, ""), |(c, r)| (c, r));
        match cmd {
            "page" => {
                if let Source::Tab(id) = from {
                    self.on_page(id, rest);
                }
                false
            }
            "cosmetic" => {
                if let Source::Tab(id) = from {
                    self.cosmetic_reply(id, rest, None);
                }
                false
            }
            "cosmeticsweep" => {
                if let Source::Tab(id) = from {
                    self.on_cosmetic_sweep(id, rest);
                }
                false
            }
            "suggest" => {
                match from {
                    Source::Chrome => self.on_suggest_chrome(rest),
                    // Only the internal new-tab page may ask for local
                    // suggestions. Ordinary web pages must never
                    // receive history/bookmark data: any page script
                    // can post IPC, so this gate is load-bearing.
                    Source::Tab(id)
                        if self.tab(id).is_some_and(|t| t.is_newtab && !t.is_settings) =>
                    {
                        self.reply_suggestions(Some(id), rest)
                    }
                    _ => {}
                }
                false
            }
            "suggestsel" => {
                if matches!(from, Source::Chrome) {
                    self.on_suggest_sel(rest);
                }
                false
            }
            "suggesthide" => {
                if matches!(from, Source::Chrome | Source::Panel) {
                    self.suggest_open = false;
                    self.sync_panel();
                }
                false
            }
            "panelclose" => {
                if matches!(from, Source::Panel | Source::Chrome) {
                    self.close_all_panels();
                    self.layout();
                    self.refresh_chrome();
                    self.sync_panel();
                    self.refocus_chrome();
                }
                false
            }
            "paneloutside" => {
                // Mousedown anywhere in chrome (except the panel toggle
                // buttons, filtered page-side) or in a page dismisses the
                // floating panel. No refocus: the click's target keeps
                // the keyboard focus it just took.
                if matches!(from, Source::Chrome | Source::Tab(_)) && self.panel_kind().is_some() {
                    self.close_all_panels();
                    self.layout();
                    self.refresh_chrome();
                    self.sync_panel();
                }
                false
            }
            "key" => match rest {
                "newtab" => {
                    self.new_tab(false);
                    false
                }
                "incognito" => {
                    self.new_tab(true);
                    false
                }
                "closetab" => {
                    let idx = self.active;
                    self.close_tab_at(idx)
                }
                "focusaddr" => {
                    self.eval_chrome("if(window.rbFocusAddr)window.rbFocusAddr();");
                    false
                }
                "find" => {
                    self.toggle_find();
                    false
                }
                "zoomin" => {
                    self.step_zoom(1);
                    false
                }
                "zoomout" => {
                    self.step_zoom(-1);
                    false
                }
                "cyclenext" => {
                    let next = (self.active + 1) % self.tabs.len().max(1);
                    self.switch_to(next);
                    false
                }
                "cycleprev" => {
                    let len = self.tabs.len().max(1);
                    let prev = (self.active + len - 1) % len;
                    self.switch_to(prev);
                    false
                }
                _ => false,
            },
            "ready" => {
                self.refresh_chrome();
                false
            }
            "go" => {
                let allowed = matches!(from, Source::Chrome | Source::Panel)
                    || matches!(from, Source::Tab(id) if self.tab(id).is_some_and(|t| t.is_newtab || t.is_settings));
                if allowed && !rest.trim().is_empty() {
                    self.suggest_open = false;
                    if rest.trim() == "rustbrave://settings" {
                        self.open_settings_tab();
                    } else {
                        let url = core::resolve_address_with_engine(rest, self.settings_engine);
                        self.navigate_active(url);
                    }
                }
                false
            }
            "fav" => {
                if let Source::Tab(id) = from {
                    self.on_favicon(id, rest);
                }
                false
            }
            "favcandidates" => {
                if let Source::Tab(id) = from {
                    self.on_favicon_candidates(id, rest);
                }
                false
            }
            "media" => {
                if let Source::Tab(id) = from {
                    self.on_media(id, rest);
                }
                false
            }
            "ytstrip" => {
                if let Source::Tab(id) = from {
                    self.on_yt_strips(id, rest);
                }
                false
            }
            "jserr" => {
                if let Source::Tab(id) = from
                    && let Ok(n) = rest.trim().parse::<u64>()
                    && let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id)
                {
                    tab.js_errors = n.min(1_000_000);
                }
                false
            }
            "settheme" => {
                let from_settings =
                    matches!(from, Source::Tab(id) if self.tab(id).is_some_and(|t| t.is_settings));
                if matches!(from, Source::Chrome) || from_settings {
                    self.apply_theme_setting(rest);
                }
                false
            }
            "setblocker" => {
                let from_settings =
                    matches!(from, Source::Tab(id) if self.tab(id).is_some_and(|t| t.is_settings));
                if matches!(from, Source::Chrome) || from_settings {
                    self.apply_blocker_setting(rest);
                }
                false
            }
            "updatelists" => {
                let from_settings =
                    matches!(from, Source::Tab(id) if self.tab(id).is_some_and(|t| t.is_settings));
                if matches!(from, Source::Chrome) || from_settings {
                    self.spawn_list_update(true);
                    self.refresh_chrome();
                }
                false
            }
            "setsuggest" => {
                let from_settings =
                    matches!(from, Source::Tab(id) if self.tab(id).is_some_and(|t| t.is_settings));
                if matches!(from, Source::Chrome) || from_settings {
                    self.apply_suggest_setting(rest);
                }
                false
            }
            "cleardata" => {
                let from_settings =
                    matches!(from, Source::Tab(id) if self.tab(id).is_some_and(|t| t.is_settings));
                if from_settings {
                    self.clear_browsing_data(rest);
                }
                false
            }
            "setwallpaper" => {
                let from_settings =
                    matches!(from, Source::Tab(id) if self.tab(id).is_some_and(|t| t.is_settings));
                if from_settings {
                    self.apply_wallpaper(rest);
                }
                false
            }
            "clearwallpaper" => {
                let from_settings =
                    matches!(from, Source::Tab(id) if self.tab(id).is_some_and(|t| t.is_settings));
                if from_settings {
                    self.clear_wallpaper();
                }
                false
            }
            "topadd" | "topedit" | "topremove" | "topundo" | "topmove" => {
                // Shortcut mutations come only from a normal New Tab page.
                // Any web page can post IPC, so this gate is load-bearing:
                // without it a page could rewrite the user's shortcuts.
                if let Source::Tab(id) = from
                    && self
                        .tab(id)
                        .is_some_and(|t| t.is_newtab && !t.is_settings && !t.is_incognito)
                {
                    self.on_shortcut_cmd(id, cmd, rest);
                }
                false
            }
            _ => {
                if !matches!(from, Source::Chrome | Source::Panel) {
                    return false;
                }
                match cmd {
                    "back" => self.eval_active("history.back();"),
                    "forward" => self.eval_active("history.forward();"),
                    "reload" => {
                        if let Some(tab) = self.active_tab_mut()
                            && let Some(view) = &tab.view
                            && view.reload().is_ok()
                        {
                            if !tab.loading {
                                tab.loading = true;
                            }
                            self.refresh_chrome();
                        }
                    }
                    "home" => {
                        if self
                            .active_tab()
                            .is_some_and(|t| !t.is_newtab && !t.is_settings)
                        {
                            self.new_tab(false);
                        }
                    }
                    "newtab" => self.new_tab(false),
                    "incognito" => self.new_tab(true),
                    "tab" => {
                        if let Ok(id) = rest.parse::<u64>()
                            && let Some(idx) = self.tabs.iter().position(|t| t.id == id)
                        {
                            self.switch_to(idx);
                        }
                    }
                    "closetab" => {
                        if let Ok(id) = rest.parse::<u64>()
                            && let Some(idx) = self.tabs.iter().position(|t| t.id == id)
                        {
                            return self.close_tab_at(idx);
                        }
                        return false;
                    }
                    "star" => self.toggle_star(),
                    "history" => {
                        self.history_open = !self.history_open;
                        self.downloads_open = false;
                        self.shields_open = false;
                        self.media_open = false;
                        if self.history_open {
                            self.ensure_panel_window();
                        }
                        self.layout();
                        self.refresh_chrome();
                        self.sync_panel();
                    }
                    "downloads" => {
                        self.downloads_open = !self.downloads_open;
                        if self.downloads_open {
                            self.history_open = false;
                            self.shields_open = false;
                            self.media_open = false;
                            self.ensure_panel_window();
                        }
                        self.layout();
                        self.refresh_chrome();
                        self.sync_panel();
                    }
                    "settings" => self.open_settings_tab(),
                    "engine" => {
                        if let Some(engine) = core::SearchEngine::parse(rest) {
                            self.settings_engine = engine;
                            let mut settings = Settings::load_default();
                            settings.search_engine = engine.as_str().to_string();
                            let _ = settings.save_default();
                            self.refresh_chrome();
                        }
                    }
                    "dlopen" => {
                        if let Ok(id) = rest.parse::<u64>() {
                            self.open_download(id, false);
                        }
                    }
                    "dlfolder" => {
                        if let Ok(id) = rest.parse::<u64>() {
                            self.open_download(id, true);
                        }
                    }
                    "dlkeep" => {
                        if let Ok(id) = rest.parse::<u64>() {
                            self.keep_download(id);
                        }
                    }
                    "dldiscard" => {
                        if let Ok(id) = rest.parse::<u64>() {
                            self.discard_download(id);
                        }
                    }
                    "dlclear" => self.clear_finished_downloads(),
                    "findtoggle" => self.toggle_find(),
                    "find" => {
                        self.find_text = rest.to_string();
                        self.apply_find();
                    }
                    "findnext" => self.apply_find(),
                    "zoomin" => self.step_zoom(1),
                    "zoomout" => self.step_zoom(-1),
                    "shieldspanel" => {
                        self.shields_open = !self.shields_open;
                        if self.shields_open {
                            self.media_open = false;
                            self.flush_block_total();
                            self.ensure_panel_window();
                        }
                        self.layout();
                        self.refresh_chrome();
                        self.sync_panel();
                    }
                    "shieldtoggle" => self.toggle_shields_active(),
                    "tabmute" => {
                        if let Ok(id) = rest.parse::<u64>() {
                            self.toggle_tab_mute(id);
                        }
                    }
                    "mediapanel" => {
                        self.media_open = !self.media_open;
                        if self.media_open {
                            self.shields_open = false;
                            self.ensure_panel_window();
                        }
                        self.layout();
                        self.refresh_chrome();
                        self.sync_panel();
                    }
                    "mediacmd" => self.media_command(rest),
                    _ => {}
                }
                false
            }
        }
    }

    fn on_media(&mut self, id: u64, rest: &str) {
        let Some(state) = MediaState::parse(rest) else {
            return;
        };
        let mut changed = false;
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            if state.playing {
                tab.media_seen = true;
            }
            if tab.media != state {
                tab.media = state;
                changed = true;
            }
        }
        if changed {
            self.refresh_chrome();
        }
    }

    /// Shortcut mutation from a New Tab page. Errors stay in the
    /// Add/Edit dialog; success re-renders every open New Tab so two
    /// tabs never disagree about the shortcut list.
    fn on_shortcut_cmd(&mut self, id: u64, cmd: &str, rest: &str) {
        match cmd {
            "topadd" | "topedit" => {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(rest) else {
                    return;
                };
                let title = value.get("t").and_then(|v| v.as_str()).unwrap_or("");
                let url = value.get("u").and_then(|v| v.as_str()).unwrap_or("");
                let result: Result<usize, crate::store::ShortcutError> = if cmd == "topadd" {
                    self.store.add_shortcut(title, url)
                } else {
                    let Some(index) = value
                        .get("i")
                        .and_then(|v| v.as_u64())
                        .and_then(|i| usize::try_from(i).ok())
                    else {
                        return;
                    };
                    self.store
                        .update_shortcut(index, title, url)
                        .map(|()| index)
                };
                match result {
                    Ok(index) => {
                        self.refresh_newtabs();
                        self.eval_tab(id, "if(window.rbTopSaved)window.rbTopSaved();");
                        if let Some(shortcut) = self.store.shortcuts.get(index) {
                            let url = shortcut.url.clone();
                            self.spawn_shortcut_favicon(&url);
                        }
                    }
                    Err(error) => self.eval_tab(
                        id,
                        &format!(
                            "if(window.rbTopError)window.rbTopError({});",
                            js_json(&shortcut_error_text(error))
                        ),
                    ),
                }
            }
            "topremove" => {
                let Ok(index) = rest.trim().parse::<usize>() else {
                    return;
                };
                let Some(removed) = self.store.remove_shortcut(index) else {
                    return;
                };
                self.refresh_newtabs();
                // Undo carries the removed entry and its old slot; the
                // toast text is informational only.
                let undo = serde_json::json!({
                    "i": index,
                    "t": removed.title,
                    "u": removed.url,
                });
                self.eval_tab(
                    id,
                    &format!(
                        "if(window.rbTopToast)window.rbTopToast({}, {});",
                        js_json(&format!("Removed {}", removed.title)),
                        js_json(&undo)
                    ),
                );
            }
            "topundo" => {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(rest) else {
                    return;
                };
                let (Some(index), Some(title), Some(url)) = (
                    value.get("i").and_then(|v| v.as_u64()),
                    value.get("t").and_then(|v| v.as_str()),
                    value.get("u").and_then(|v| v.as_str()),
                ) else {
                    return;
                };
                match self.store.restore_shortcut(index as usize, title, url) {
                    Ok(_) => self.refresh_newtabs(),
                    Err(error) => self.eval_tab(
                        id,
                        &format!(
                            "if(window.rbTopToast)window.rbTopToast({}, null);",
                            js_json(&shortcut_error_text(error))
                        ),
                    ),
                }
            }
            "topmove" => {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(rest) else {
                    return;
                };
                let (Some(from), Some(to)) = (
                    value.get("from").and_then(|v| v.as_u64()),
                    value.get("to").and_then(|v| v.as_u64()),
                ) else {
                    return;
                };
                if self.store.move_shortcut(from as usize, to as usize) {
                    self.refresh_newtabs();
                }
            }
            _ => {}
        }
    }

    /// Push the saved shortcut list into every open, non-private New
    /// Tab. Icons come from the same cache as tabs, so a tile and its
    /// tab always agree.
    fn refresh_newtabs(&self) {
        let payload = js_json(&self.shortcut_payload());
        let wallpaper = js_json(&wallpaper_data_url());
        for tab in &self.tabs {
            if tab.is_newtab
                && !tab.is_settings
                && !tab.is_incognito
                && let Some(view) = &tab.view
            {
                let _ = view.evaluate_script(&format!(
                    "if(window.rbWallpaper)window.rbWallpaper({wallpaper});\
                     if(window.rbTopRender)window.rbTopRender({payload});"
                ));
            }
        }
    }

    fn shortcut_payload(&self) -> Vec<serde_json::Value> {
        self.store
            .shortcuts
            .iter()
            .map(|shortcut| {
                let host = favicon::keyed_host(&shortcut.url);
                serde_json::json!({
                    "t": shortcut.title,
                    "u": shortcut.url,
                    "f": self.favicons.get(&host).cloned().unwrap_or_default(),
                })
            })
            .collect()
    }

    /// Push blocker state into the page: cosmetic hide selectors for
    /// this URL plus the active flag the page script consults
    /// (cosmetic sweep and the YouTube player-API strip; the flag is
    /// initialised to `true` by PAGE_SCRIPT itself so early player
    /// requests are already gated correctly before this push).
    fn apply_page_blocking(&mut self, id: u64, url: &str) {
        let host = favicon::keyed_host(url);
        let (enabled, shields_off) = {
            let s = self.shared_block.lock().unwrap_or_else(|p| p.into_inner());
            (s.enabled, s.shields_off.clone())
        };
        let active = enabled && !shields_off.iter().any(|h| h == &host);
        let (css, rules) = if active {
            let eng = core::lock_engine(&self.adblock_engine);
            let res = core::url_cosmetic(&eng, url);
            (res.css, res.rules)
        } else {
            (String::new(), 0)
        };
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        tab.cosmetic_rules = rules as u32;
        if let Some(view) = &tab.view {
            let _ = view.evaluate_script(&format!(
                "window.__rbAdblockActive={};if(window.__rbApplyCosmeticCss)window.__rbApplyCosmeticCss({},{})",
                active,
                js_json(&css),
                js_json(&url)
            ));
        }
    }

    /// Cosmetic reply path: the page asks for the stylesheet for its own
    /// URL (`cosmetic` IPC) and, for the generic sweep, posts the
    /// classes/ids present in its DOM (`cosmeticsweep` IPC). Replies are
    /// tagged with the URL so a late answer cannot style a page the user
    /// has already navigated away from (SPA). Gating mirrors
    /// `apply_page_blocking`: master switch + per-site Shields.
    fn cosmetic_reply(&mut self, id: u64, url: &str, sweep: Option<(Vec<String>, Vec<String>)>) {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        if self.tabs[idx].view.is_none() {
            return;
        }
        let host = favicon::keyed_host(url);
        let (enabled, shields_off) = {
            let s = self.shared_block.lock().unwrap_or_else(|p| p.into_inner());
            (s.enabled, s.shields_off.clone())
        };
        let active = enabled && !shields_off.iter().any(|h| h == &host);
        let (css, rules) = if active {
            let eng = core::lock_engine(&self.adblock_engine);
            let res = core::url_cosmetic(&eng, url);
            let mut rules = res.rules;
            let css = match sweep {
                Some((classes, ids)) if !res.generichide => {
                    let (generic, generic_rules) =
                        core::generic_cosmetic_css(&eng, &classes, &ids, &res.exceptions);
                    rules += generic_rules;
                    let mut all = res.css;
                    all.push_str(&generic);
                    all
                }
                _ => res.css,
            };
            (css, rules)
        } else {
            (String::new(), 0)
        };
        self.tabs[idx].cosmetic_rules = rules as u32;
        if let Some(view) = &self.tabs[idx].view {
            let _ = view.evaluate_script(&format!(
                "window.__rbAdblockActive={};if(window.__rbApplyCosmeticCss)window.__rbApplyCosmeticCss({},{})",
                active,
                js_json(&css),
                js_json(&url)
            ));
        }
    }

    fn on_cosmetic_sweep(&mut self, id: u64, payload: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
            return;
        };
        let url = value
            .get("u")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let names = |key: &str| -> Vec<String> {
            value
                .get(key)
                .and_then(serde_json::Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(serde_json::Value::as_str)
                        .take(2048)
                        .map(|s| s.chars().take(256).collect())
                        .collect()
                })
                .unwrap_or_default()
        };
        let (classes, ids) = (names("c"), names("i"));
        self.cosmetic_reply(id, &url, Some((classes, ids)));
    }

    /// Page-script report of YouTube `adPlacements` deletions it
    /// actually performed (cumulative for the current page). This is
    /// a factual page-side count of performed modifications — unlike
    /// the removed `pageblocks` heuristic, nothing is inferred.
    fn on_yt_strips(&mut self, id: u64, rest: &str) {
        if let Ok(n) = rest.trim().parse::<u64>()
            && let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id)
        {
            let n = n.min(1_000_000);
            if tab.yt_strips != n {
                tab.yt_strips = n;
                if self.shields_open {
                    self.refresh_chrome();
                }
            }
        }
    }

    fn blocked_total_now(&self) -> u64 {
        self.shared_block
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .total
    }

    /// Persist the proxy's lifetime counter (single writer: UI thread).
    fn flush_block_total(&self) {
        let total = self.blocked_total_now();
        let mut settings = Settings::load_default();
        if settings.blocked_total != total {
            settings.blocked_total = total;
            let _ = settings.save_default();
        }
    }

    fn apply_blocker_setting(&mut self, value: &str) {
        let value = value.trim().to_lowercase();
        if !matches!(value.as_str(), "on" | "off") {
            return;
        }
        {
            let mut state = self.shared_block.lock().unwrap_or_else(|p| p.into_inner());
            state.enabled = value == "on";
        }
        let mut settings = Settings::load_default();
        settings.blocker = value;
        settings.blocked_total = self.blocked_total_now();
        let _ = settings.save_default();
        // Re-push page state (active flag + cosmetic CSS) to open
        // pages now; proxy enforcement is already immediate, and
        // without this the page side lags until the next navigation.
        self.repush_all_page_blocking();
        self.refresh_chrome();
        self.update_settings_pages();
    }

    /// Re-apply page-level blocking state to every loaded tab.
    fn repush_all_page_blocking(&mut self) {
        let targets: Vec<(u64, String)> = self
            .tabs
            .iter()
            .filter(|t| !t.is_newtab && !t.is_settings && !t.url.is_empty())
            .map(|t| (t.id, t.url.clone()))
            .collect();
        for (id, url) in targets {
            self.apply_page_blocking(id, &url);
        }
    }

    /// Fetch catalogued filter lists on a background thread. With
    /// `force_all` every catalogued list is attempted (manual
    /// update); otherwise only due lists (missing or past TTL,
    /// with retry backoff) are fetched.
    fn spawn_list_update(&mut self, force_all: bool) {
        if self.lists_updating {
            return;
        }
        let names: Vec<String> = if force_all {
            lists::CATALOG.iter().map(|c| c.name.to_string()).collect()
        } else {
            lists::due_names()
        };
        if names.is_empty() {
            return;
        }
        self.lists_updating = true;
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let results: Vec<(String, String, bool)> = lists::update_names(&names)
                .into_iter()
                .map(|(name, result)| match result {
                    Ok(lists::UpdateOutcome::Updated { rules, .. }) => {
                        (name, format!("updated ({rules} rules)"), true)
                    }
                    Ok(lists::UpdateOutcome::NotModified) => {
                        (name, "already current".to_string(), true)
                    }
                    Err(e) => (name, e.to_string(), false),
                })
                .collect();
            let _ = proxy.send_event(UserEvent::FilterListsUpdated { results });
        });
    }

    fn apply_suggest_setting(&mut self, value: &str) {
        let value = value.trim().to_lowercase();
        if !matches!(value.as_str(), "on" | "off") {
            return;
        }
        self.suggest_remote = value == "on";
        let mut settings = Settings::load_default();
        settings.suggest_remote = self.suggest_remote;
        let _ = settings.save_default();
        self.refresh_chrome();
        self.update_settings_pages();
    }

    /// Save a New Tab wallpaper sent by the Settings page. The page has
    /// already downscaled and re-encoded the pick to JPEG; the native
    /// side still verifies the prefix, the base64 payload, the JPEG magic
    /// and a hard 2 MiB cap before writing anything.
    fn apply_wallpaper(&mut self, data_url: &str) {
        const PREFIX: &str = "data:image/jpeg;base64,";
        let Some(encoded) = data_url.trim().strip_prefix(PREFIX) else {
            return;
        };
        let Some(bytes) = favicon::base64_decode(encoded) else {
            return;
        };
        if bytes.is_empty()
            || bytes.len() > 2 * 1024 * 1024
            || !bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        {
            return;
        }
        let path = crate::store::wallpaper_path();
        if let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return;
        }
        let tmp = path.with_extension("jpg.tmp");
        if std::fs::write(&tmp, &bytes).is_err() {
            return;
        }
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        self.refresh_newtabs();
        self.update_settings_pages();
    }

    fn clear_wallpaper(&mut self) {
        let _ = std::fs::remove_file(crate::store::wallpaper_path());
        self.refresh_newtabs();
        self.update_settings_pages();
    }

    /// Local suggestions reply for the address bar (`None`) or a new-tab
    /// search box (`Some(tab)`). The payload echoes the query so the page
    /// can drop stale answers.
    fn reply_suggestions(&self, tab: Option<u64>, query: &str) {
        // Incognito new tabs get no local or remote suggestions:
        // normal-profile history must never surface there.
        let incognito = tab.is_some_and(|id| self.tab(id).is_some_and(|t| t.is_incognito));
        let view = match tab {
            Some(id) => self.tab(id).and_then(|t| t.view.as_ref()),
            None => self.chrome.as_ref(),
        };
        let Some(view) = view else {
            return;
        };
        let items: Vec<serde_json::Value> = if incognito {
            Vec::new()
        } else {
            core::suggestions(&self.store.bookmarks, &self.store.history, query, 8)
                .iter()
                .map(|s| serde_json::json!({"t": s.title, "u": s.url, "k": s.kind.as_str()}))
                .collect()
        };
        let remote =
            !incognito && self.suggest_remote && self.settings_engine != core::SearchEngine::Brave;
        let payload = serde_json::json!({
            "for": query,
            "items": items,
            "remote": remote,
            "engine": self.settings_engine.as_str(),
        });
        let _ = view.evaluate_script(&format!(
            "window.rbSuggest&&rbSuggest({});",
            js_json(&payload)
        ));
        if remote {
            self.spawn_remote_fetch(tab, query);
        }
    }

    fn suggest_phys_rect(
        &self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        items: usize,
    ) -> Option<(i32, i32, u32, u32)> {
        let win = self.window.as_ref()?;
        let origin = win.inner_position().ok()?;
        let s = self.scale;
        let row_h = (items as f64 * 36.0 + 12.0).clamp(48.0, 330.0);
        Some((
            (f64::from(origin.x) + x * s).round() as i32,
            (f64::from(origin.y) + (y + h + 6.0) * s).round() as i32,
            (w * s).round() as u32,
            (row_h * s).round() as u32,
        ))
    }

    fn on_suggest_chrome(&mut self, payload: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
            return;
        };
        let q = value
            .get("q")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let num = |k: &str| value.get(k).and_then(serde_json::Value::as_f64);
        let rect = match (num("x"), num("y"), num("w"), num("h")) {
            (Some(x), Some(y), Some(w), Some(h)) => Some((x, y, w, h)),
            _ => None,
        };
        self.reply_suggestions_chrome(&q, rect);
    }

    /// Address-bar suggestions render in the popup webview (the chrome
    /// webview is only as tall as the toolbar, so an in-chrome dropdown
    /// would be clipped). Chrome JS still owns keyboard state and the
    /// remote fetch; it receives the same payload via `rbSuggestState`.
    fn reply_suggestions_chrome(&mut self, query: &str, rect: Option<(f64, f64, f64, f64)>) {
        self.ensure_panel_window();
        self.close_all_panels();
        let items = core::suggestions(&self.store.bookmarks, &self.store.history, query, 8);
        self.suggest_items = items.len();
        let remote = self.suggest_remote && self.settings_engine != core::SearchEngine::Brave;
        self.suggest_open = !items.is_empty() || remote;
        if let Some((x, y, w, h)) = rect {
            self.suggest_rect = self.suggest_phys_rect(x, y, w, h, self.suggest_items);
        }
        let item_objs: Vec<serde_json::Value> = items
            .iter()
            .map(|s| serde_json::json!({"t": s.title, "u": s.url, "k": s.kind.as_str()}))
            .collect();
        let panel_payload = serde_json::json!({"for": query, "items": item_objs});
        self.suggest_payload = Some(js_json(&panel_payload));
        if let Some(view) = &self.panel_view {
            let _ = view.evaluate_script(&format!(
                "window.rbSugShow&&rbSugShow({});",
                js_json(&panel_payload)
            ));
        }
        if let Some(chrome) = &self.chrome {
            let payload = serde_json::json!({
                "for": query,
                "items": item_objs,
                "remote": remote,
                "engine": self.settings_engine.as_str(),
            });
            let _ = chrome.evaluate_script(&format!(
                "window.rbSuggestState&&rbSuggestState({});",
                js_json(&payload)
            ));
        }
        self.suggest_query = query.to_string();
        if remote {
            self.spawn_remote_fetch(None, query);
        }
        self.sync_panel();
    }

    fn on_suggest_sel(&mut self, payload: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
            return;
        };
        let sel = value
            .get("sel")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(-1);
        let num = |k: &str| value.get(k).and_then(serde_json::Value::as_f64);
        if let (Some(x), Some(y), Some(w), Some(h)) = (num("x"), num("y"), num("w"), num("h")) {
            self.suggest_rect = self.suggest_phys_rect(x, y, w, h, self.suggest_items);
        }
        if let Some(view) = &self.panel_view {
            let _ = view.evaluate_script(&format!("window.rbSugSel&&rbSugSel({sel});"));
        }
        self.sync_panel();
    }

    /// Fetch opt-in remote completions off the UI thread; the result
    /// returns as `UserEvent::RemoteSuggestions`.
    fn spawn_remote_fetch(&self, tab: Option<u64>, query: &str) {
        let proxy = self.proxy.clone();
        let query_owned = query.to_string();
        std::thread::spawn(move || {
            let items = fetch_remote_suggestions(&query_owned);
            let _ = proxy.send_event(UserEvent::RemoteSuggestions {
                tab,
                query: query_owned,
                items,
            });
        });
    }

    /// Apply opt-in remote completions fetched in Rust. Texts become
    /// search URLs here so pages never decide navigation targets.
    /// Address-bar replies whose query no longer matches the current
    /// box text are dropped as stale.
    fn apply_remote_suggestions(&mut self, tab: Option<u64>, query: &str, texts: Vec<String>) {
        if !self.suggest_remote {
            return;
        }
        if tab.is_none() && query != self.suggest_query {
            return;
        }
        let items: Vec<serde_json::Value> = texts
            .iter()
            .take(8)
            .map(|t| {
                serde_json::json!({
                    "t": t.chars().take(200).collect::<String>(),
                    "u": core::search_url(self.settings_engine, t),
                    "k": "search",
                })
            })
            .collect();
        let out = serde_json::json!({"for": query, "items": items.clone()});
        match tab {
            Some(id) => {
                if let Some(view) = self.tab(id).and_then(|t| t.view.as_ref()) {
                    let _ = view.evaluate_script(&format!(
                        "window.rbSuggestRemote&&rbSuggestRemote({});",
                        js_json(&out)
                    ));
                }
            }
            None => {
                // Address-bar remote items render in the popup dropdown.
                self.suggest_items += items.len();
                if let Some(rect) = &mut self.suggest_rect {
                    let h_log = (self.suggest_items as f64 * 36.0 + 12.0).clamp(48.0, 330.0);
                    rect.3 = (h_log * self.scale).round() as u32;
                }
                if let Some(view) = &self.panel_view {
                    let _ = view.evaluate_script(&format!(
                        "window.rbSugRemote&&rbSugRemote({});",
                        js_json(&out)
                    ));
                }
                if self.suggest_items == 0 {
                    self.suggest_open = false;
                }
                self.sync_panel();
            }
        }
    }

    fn set_shields_down(&self, host: &str, down: bool) {
        {
            let mut state = self.shared_block.lock().unwrap_or_else(|p| p.into_inner());
            if down {
                if !state.shields_off.iter().any(|h| h == host) {
                    state.shields_off.push(host.to_string());
                }
            } else {
                state.shields_off.retain(|h| h != host);
            }
        }
        let mut settings = Settings::load_default();
        if down {
            if !settings.shields_off.iter().any(|h| h == host) {
                settings.shields_off.push(host.to_string());
            }
        } else {
            settings.shields_off.retain(|h| h != host);
        }
        settings.blocked_total = self.blocked_total_now();
        let _ = settings.save_default();
    }

    fn toggle_shields_active(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.is_newtab || tab.is_settings {
            return;
        }
        let host = favicon::keyed_host(&tab.url);
        if host.is_empty() {
            return;
        }
        let down_now = {
            let state = self.shared_block.lock().unwrap_or_else(|p| p.into_inner());
            state.shields_off.iter().any(|h| h == &host)
        };
        self.set_shields_down(&host, !down_now);
        self.repush_all_page_blocking();
        self.refresh_chrome();
    }

    fn toggle_tab_mute(&mut self, id: u64) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        tab.media.muted = !tab.media.muted;
        let action = if tab.media.muted { "mute" } else { "unmute" };
        if let Some(view) = &tab.view
            && let Some(js) = media_eval(action, 0)
        {
            let _ = view.evaluate_script(&js);
        }
        self.refresh_chrome();
    }

    fn media_command(&mut self, rest: &str) {
        let mut parts = rest.split('\t');
        let (Some(id_text), Some(action)) = (parts.next(), parts.next()) else {
            return;
        };
        let Ok(id) = id_text.parse::<u64>() else {
            return;
        };
        let value: u8 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        let effective: &str = match action {
            "mutetoggle" => {
                tab.media.muted = !tab.media.muted;
                if tab.media.muted { "mute" } else { "unmute" }
            }
            "volume" => {
                tab.media.volume = value.min(100);
                tab.media.muted = false;
                "volume"
            }
            other => other,
        };
        if let Some(view) = &tab.view
            && let Some(js) = media_eval(effective, value)
        {
            let _ = view.evaluate_script(&js);
        }
        self.refresh_chrome();
    }

    fn shields_payload(&self) -> serde_json::Value {
        let (enabled, total, session, shields_off) = {
            let s = self.shared_block.lock().unwrap_or_else(|p| p.into_inner());
            (s.enabled, s.total, s.session, s.shields_off.clone())
        };
        let events = crate::proxy::events_snapshot(&self.shared_block);
        let (host, down, net, cosmetic, yt, jserr, recent) = match self.active_tab() {
            Some(tab) if !tab.is_newtab && !tab.is_settings => {
                let host = favicon::keyed_host(&tab.url);
                let down = shields_off.iter().any(|h| h == &host);
                // Verified network events attributable to this page:
                // tab-attributed (navigation/WebView2) or HTTP proxy
                // events whose Referer origin is this page, at or
                // after the tab's last top-level navigation.
                let mut net = 0u64;
                let mut recent: Vec<serde_json::Value> = Vec::new();
                for ev in events.iter().rev() {
                    if ev.category != "network" || ev.ts < tab.nav_ts {
                        continue;
                    }
                    // Profile-scoped events (worker requests, fallback
                    // CONNECT blocks) have no honest page attribution
                    // and must never inflate "this page".
                    if ev.scope == crate::proxy::BlockScope::Profile {
                        continue;
                    }
                    let mine = ev.tab_id == Some(tab.id)
                        || (!ev.page_origin.is_empty() && ev.page_origin == host);
                    if !mine {
                        continue;
                    }
                    net += 1;
                    if recent.len() < 8 {
                        recent.push(serde_json::json!({
                            "h": ev.dest_host,
                            "t": ev.resource_type,
                            "s": ev.source,
                        }));
                    }
                }
                // Tab-attributed blocks are also kept on the tab for
                // the moments events rotate out of the retained log.
                let net = net.max(tab.net_blocked);
                (
                    host,
                    down,
                    net,
                    tab.cosmetic_rules,
                    tab.yt_strips,
                    tab.js_errors,
                    recent,
                )
            }
            _ => (String::new(), false, 0, 0, 0, 0, Vec::new()),
        };
        serde_json::json!({
            "host": host,
            "down": down,
            "on": enabled,
            "net": net,
            "cosmetic": cosmetic,
            "yt": yt,
            "jserr": jserr,
            "recent": recent,
            "session": session,
            "total": total,
            "lists_text": lists_status_text(),
        })
    }

    fn media_payload(&self) -> serde_json::Value {
        let items: Vec<serde_json::Value> = self
            .tabs
            .iter()
            .filter(|t| t.media_seen)
            .map(|t| {
                serde_json::json!({
                    "id": t.id,
                    "t": if t.media.title.is_empty() {
                        t.display_title()
                    } else {
                        t.media.title.clone()
                    },
                    "playing": t.media.playing,
                    "muted": t.media.muted,
                    "vol": t.media.volume,
                })
            })
            .collect();
        serde_json::json!({"items": items, "open": self.media_open})
    }

    fn toggle_find(&mut self) {
        self.find_visible = !self.find_visible;
        self.layout();
        self.refresh_chrome();
        if self.find_visible {
            self.eval_chrome(
                "var f=document.getElementById('findtext');if(f){f.focus();f.select();}",
            );
        }
    }

    fn apply_find(&self) {
        if !self.find_text.is_empty() {
            self.eval_active(&format!("window.find({});", js_json(&self.find_text)));
        }
    }

    fn step_zoom(&mut self, delta: i32) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let next = tab.zoom_idx as i32 + delta;
            tab.zoom_idx = next.clamp(0, (ZOOMS.len() - 1) as i32) as usize;
        }
        self.apply_zoom();
        self.refresh_chrome();
    }

    fn apply_zoom(&self) {
        if let Some(tab) = self.active_tab() {
            if tab.is_newtab {
                return;
            }
            let zoom = f64::from(ZOOMS[tab.zoom_idx]) / 100.0;
            if let Some(view) = &tab.view {
                let _ = view.evaluate_script(&format!(
                    "if(document.body){{document.body.style.zoom='{zoom}';}}"
                ));
            }
        }
    }

    fn toggle_star(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.is_newtab || tab.is_settings || tab.url.is_empty() {
            return;
        }
        let (title, url) = (tab.display_title(), tab.url.clone());
        self.store.toggle_bookmark(&title, &url);
        self.refresh_chrome();
    }

    /// Resolve a stored theme value to the effective light/dark,
    /// asking Windows when set to "system".
    fn apply_theme_setting(&mut self, value: &str) {
        let mut settings = Settings::load_default();
        let value = value.trim().to_lowercase();
        if !matches!(value.as_str(), "light" | "dark" | "system") {
            return;
        }
        settings.theme = value.clone();
        let _ = settings.save_default();
        self.settings_theme = value;
        self.theme = resolve_theme(&self.settings_theme);
        self.apply_theme_live();
        self.refresh_chrome();
        self.update_settings_pages();
    }

    /// Push the effective theme to the chrome and every open view
    /// without rebuilding anything (web pages only get the harmless
    /// error-overlay tint variable).
    fn apply_theme_live(&self) {
        let theme = self.theme;
        self.eval_chrome(&format!("window.rbTheme&&rbTheme('{theme}');"));
        for tab in &self.tabs {
            if let Some(view) = &tab.view {
                let _ = view.evaluate_script(&format!(
                    "window.rbInternal&&(document.documentElement.dataset.theme='{theme}');\
                     window.rbSetTheme&&rbSetTheme('{theme}');"
                ));
            }
        }
    }

    /// Re-render the settings pages after a data change (theme picked,
    /// data cleared) so their controls reflect the saved state.
    fn update_settings_pages(&self) {
        for tab in &self.tabs {
            if tab.is_settings
                && let Some(view) = &tab.view
            {
                let payload = settings_payload(self);
                let _ = view.evaluate_script(&format!(
                    "window.rbSettingsData&&rbSettingsData({});",
                    js_json(&payload)
                ));
            }
        }
    }

    fn clear_browsing_data(&mut self, what: &str) {
        match what {
            "history" => self.store.clear_history(),
            "downloads" => {
                self.downloads.clear();
                with_shared(&self.shared_downloads, |map| map.clear());
            }
            "favicons" => {
                let _ = favicon::clear_cache();
                self.favicons.clear();
            }
            _ => return,
        }
        self.refresh_chrome();
        self.update_settings_pages();
    }

    /// A data URL from a page: decode, cache (never in incognito) and
    /// remember it for the tab strip.
    /// A data-URL icon arrived from the page. Keyed under the tab's
    /// current host at arrival time.
    fn on_favicon(&mut self, id: u64, data_url: &str) {
        let Some(tab) = self.tab(id) else {
            return;
        };
        if tab.is_newtab || tab.is_settings || tab.is_incognito || tab.url.is_empty() {
            return;
        }
        if !data_url.starts_with("data:image/") || data_url.len() > 700_000 {
            return;
        }
        let Some((ext, bytes)) = favicon::parse_data_url(data_url) else {
            return;
        };
        let host = favicon::keyed_host(&tab.url);
        if host.is_empty() {
            return;
        }
        if let Some(_path) = favicon::store_bytes(&host, &ext, &bytes) {
            self.log(&format!(
                "favicon cached host={host} ext={ext} bytes={}",
                bytes.len()
            ));
        }
        self.favicons.insert(host, data_url.to_string());
        self.refresh_chrome();
    }

    /// The page suggested icon candidate URLs (link rel icons +
    /// /favicon.ico). The browser fetches them itself on a
    /// background thread — page `fetch()` is subject to CORS and
    /// `connect-src` CSP, which is exactly how cross-origin icons
    /// (e.g. Google Classroom's) used to be lost forever. Skipped
    /// when the host is already cached, and rate-limited after a
    /// failed attempt so icon-less sites are not refetched on
    /// every visit.
    fn on_favicon_candidates(&mut self, id: u64, payload: &str) {
        let Some(tab) = self.tab(id) else {
            return;
        };
        if tab.is_newtab || tab.is_settings || tab.is_incognito || tab.url.is_empty() {
            return;
        }
        let host = favicon::keyed_host(&tab.url);
        if host.is_empty() || favicon::cached_file(&host).is_some() {
            return;
        }
        let now = unix_secs();
        if let Some(last) = self.fav_attempts.get(&host)
            && now.saturating_sub(*last) < 3600
        {
            return;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
            return;
        };
        let Some(arr) = value.as_array() else {
            return;
        };
        let urls: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|u| favicon::valid_icon_url(u))
            .take(4)
            .map(str::to_string)
            .collect();
        if urls.is_empty() {
            return;
        }
        self.fav_attempts.insert(host.clone(), now);
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let Some((ext, bytes)) = favicon::fetch_icon_candidates(&urls) else {
                return;
            };
            favicon::store_bytes(&host, &ext, &bytes);
            let uri = format!(
                "data:{};base64,{}",
                favicon::ext_mime(&ext),
                favicon::base64_encode(&bytes)
            );
            let _ = proxy.send_event(UserEvent::FaviconStored { host, uri });
        });
    }

    /// Best-effort favicon for a newly added shortcut the user has not
    /// visited yet: one HTTPS `/favicon.ico` fetch through the same
    /// cache, size cap and rate limit as a visited site. Failures leave
    /// the letter tile; nothing is fetched twice within an hour.
    fn spawn_shortcut_favicon(&mut self, url: &str) {
        let host = favicon::keyed_host(url);
        if host.is_empty()
            || self.favicons.contains_key(&host)
            || favicon::cached_file(&host).is_some()
        {
            return;
        }
        let now = unix_secs();
        if let Some(last) = self.fav_attempts.get(&host)
            && now.saturating_sub(*last) < 3600
        {
            return;
        }
        self.fav_attempts.insert(host.clone(), now);
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let candidates = [format!("https://{host}/favicon.ico")];
            let Some((ext, bytes)) = favicon::fetch_icon_candidates(&candidates) else {
                return;
            };
            favicon::store_bytes(&host, &ext, &bytes);
            let uri = format!(
                "data:{};base64,{}",
                favicon::ext_mime(&ext),
                favicon::base64_encode(&bytes)
            );
            let _ = proxy.send_event(UserEvent::FaviconStored { host, uri });
        });
    }

    /// Data URI for a tab's favicon: in-memory map, else the disk
    /// cache, else `None` (tab shows the letter tile).
    fn tab_favicon(&self, tab: &Tab) -> Option<String> {
        if tab.is_newtab || tab.is_settings || tab.url.is_empty() {
            return None;
        }
        let host = favicon::keyed_host(&tab.url);
        if host.is_empty() {
            return None;
        }
        if let Some(uri) = self.favicons.get(&host) {
            return Some(uri.clone());
        }
        let path = favicon::cached_file(&host)?;
        let bytes = std::fs::read(&path).ok()?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("ico")
            .to_lowercase();
        let mime = ext_mime(&ext);
        Some(format!(
            "data:{mime};base64,{}",
            favicon::base64_encode(&bytes)
        ))
    }

    fn eval_active(&self, script: &str) {
        if let Some(tab) = self.active_tab()
            && let Some(view) = &tab.view
        {
            let _ = view.evaluate_script(script);
        }
    }

    fn eval_tab(&self, id: u64, script: &str) {
        if let Some(tab) = self.tab(id)
            && let Some(view) = &tab.view
        {
            let _ = view.evaluate_script(script);
        }
    }

    fn eval_chrome(&self, script: &str) {
        if let Some(chrome) = &self.chrome {
            let _ = chrome.evaluate_script(script);
        }
    }

    fn refresh_chrome(&self) {
        let Some(chrome) = &self.chrome else {
            return;
        };
        let tabs: Vec<serde_json::Value> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let mut obj = serde_json::json!({
                    "id": t.id,
                    "t": t.display_title(),
                    "a": i == self.active,
                    "inc": t.is_incognito,
                    "loading": t.loading,
                });
                if let Some(uri) = self.tab_favicon(t) {
                    obj["fav"] = serde_json::Value::String(uri);
                } else if !(t.is_newtab || t.is_settings) {
                    let (letter, color) = favicon::tile_for(&t.url);
                    obj["tile"] = serde_json::json!({"l": letter.to_string(), "c": color});
                }
                if t.media.playing {
                    obj["aud"] = serde_json::Value::Bool(true);
                    if t.media.muted {
                        obj["mut"] = serde_json::Value::Bool(true);
                    }
                }
                obj
            })
            .collect();
        let (addr, starred, zoom_pct) = match self.active_tab() {
            Some(tab) => (
                if tab.is_newtab || tab.is_settings {
                    if tab.is_settings {
                        "rustbrave://settings".to_string()
                    } else {
                        String::new()
                    }
                } else {
                    tab.url.clone()
                },
                !tab.is_newtab && !tab.is_settings && self.store.is_bookmarked(&tab.url),
                ZOOMS[tab.zoom_idx],
            ),
            None => (String::new(), false, ZOOMS[4]),
        };
        let loading = self.active_tab().is_some_and(|t| t.loading);
        let mut scripts: Vec<String> = vec![
            format!("window.rbTabs({});", js_json(&tabs)),
            format!("window.rbAddr({});", js_json(&addr)),
            format!("window.rbStar({});", if starred { "true" } else { "false" }),
            format!("window.rbZoom({zoom_pct});"),
            format!(
                "window.rbFind({});",
                if self.find_visible { "true" } else { "false" }
            ),
            format!("window.rbTheme&&rbTheme('{}');", self.theme),
            format!(
                "window.rbLoading({});",
                if loading { "true" } else { "false" }
            ),
        ];
        let mut panel_scripts: Vec<String> = Vec::new();
        if self.history_open {
            let bookmarks: Vec<serde_json::Value> = self
                .store
                .bookmarks
                .iter()
                .rev()
                .map(|b| {
                    let host = favicon::keyed_host(&b.url);
                    serde_json::json!({
                        "t": b.title,
                        "u": b.url,
                        "f": self.favicons.get(&host).cloned().unwrap_or_default(),
                    })
                })
                .collect();
            let history: Vec<serde_json::Value> = self
                .store
                .history
                .iter()
                .rev()
                .take(50)
                .map(|h| {
                    let host = favicon::keyed_host(&h.url);
                    serde_json::json!({
                        "t": h.title,
                        "u": h.url,
                        "f": self.favicons.get(&host).cloned().unwrap_or_default(),
                    })
                })
                .collect();
            let payload = serde_json::json!({"bookmarks": bookmarks, "history": history});
            panel_scripts.push(format!("window.rbHistory({});", js_json(&payload)));
        } else {
            panel_scripts.push("window.rbHistoryHide();".to_string());
        }
        if self.downloads_open {
            let items: Vec<serde_json::Value> = self
                .downloads
                .iter()
                .map(|item| {
                    let (partial, final_path) = self.download_paths(item);
                    let size_path = if item.status == DlStatus::Complete {
                        final_path
                    } else {
                        partial
                    };
                    let sz = std::fs::metadata(&size_path)
                        .map(|m| format_size(m.len()))
                        .unwrap_or_default();
                    let has_file = size_path.exists();
                    serde_json::json!({
                        "id": item.id,
                        "t": item.final_name,
                        "s": dl_status_text(item.status),
                        "sz": sz,
                        "held": item.status == DlStatus::Held && has_file,
                        "complete": item.status == DlStatus::Complete && has_file,
                    })
                })
                .collect();
            panel_scripts.push(format!("window.rbDownloads({});", js_json(&items)));
        } else {
            panel_scripts.push("window.rbDownloadsHide();".to_string());
        }
        let shield_state = self.shields_payload();
        scripts.push(format!(
            "window.rbShieldState&&rbShieldState({});",
            js_json(&shield_state)
        ));
        if self.shields_open {
            panel_scripts.push(format!("window.rbShields({});", js_json(&shield_state)));
        } else {
            panel_scripts.push("window.rbShieldsHide();".to_string());
        }
        let media_payload = self.media_payload();
        scripts.push(format!(
            "window.rbMediaBtn&&rbMediaBtn({});",
            js_json(&media_payload)
        ));
        panel_scripts.push(format!("window.rbMedia({});", js_json(&media_payload)));
        let result = chrome.evaluate_script(&scripts.join("\n"));
        if !panel_scripts.is_empty() {
            // Panels render in the popup webview when it exists; in the
            // no-popup fallback they render in chrome as before.
            let joined = panel_scripts.join("\n");
            match &self.panel_view {
                Some(view) => {
                    let _ = view.evaluate_script(&joined);
                }
                None => {
                    let _ = chrome.evaluate_script(&joined);
                }
            }
        }
        self.log(&format!("refresh_chrome eval -> {result:?}"));
        if self.debug {
            probe_viewport(chrome, "chrome");
        }
    }
}

fn with_shared<R>(
    shared: &SharedDownloads,
    f: impl FnOnce(&mut HashMap<PathBuf, SharedDownload>) -> R,
) -> R {
    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

fn downloads_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUSTBRAVE_DOWNLOAD_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Some(profile) = std::env::var_os("USERPROFILE")
        && !profile.is_empty()
    {
        return PathBuf::from(profile).join("Downloads");
    }
    std::env::temp_dir().join("rustbrave-downloads")
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Scheme+authority prefix of an http(s) URL, lowercased ("" when
/// neither side parses). Used to validate page-reported URLs
/// against the navigation-handler-authoritative tab URL.
fn origin_of(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return String::new();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    format!(
        "{}://{}",
        scheme.to_ascii_lowercase(),
        rest[..end].to_ascii_lowercase()
    )
}

fn format_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

fn dl_status_text(status: DlStatus) -> &'static str {
    match status {
        DlStatus::Downloading => "Downloading",
        DlStatus::Complete => "Complete",
        DlStatus::Held => "Held - risky file",
        DlStatus::Failed => "Failed",
    }
}

fn promote_file(dir: &Path, partial: &Path, final_name: &str) -> std::io::Result<PathBuf> {
    let final_name = core::dedup_name(final_name, |cand| dir.join(cand).exists());
    let dest = dir.join(&final_name);
    std::fs::rename(partial, &dest)?;
    Ok(dest)
}

fn open_with_explorer(path: &Path) {
    let _ = Command::new("explorer").arg(path).spawn();
}

fn open_folder_select(path: &Path) {
    let _ = Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn();
}

/// Minimal plain-HTTP fetch for the opt-in autocomplete endpoint. The
/// browser carries no TLS client and the endpoint answers over HTTP;
/// bounded size and timeouts, empty vec on any failure.
fn fetch_remote_suggestions(query: &str) -> Vec<String> {
    use std::io::{Read, Write};
    let url = core::suggest_remote_url(query);
    let Some(path) = url.strip_prefix("http://suggestqueries.google.com") else {
        return Vec::new();
    };
    let Ok(mut stream) = std::net::TcpStream::connect("suggestqueries.google.com:80") else {
        return Vec::new();
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(3)));
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: suggestqueries.google.com\r\nConnection: close\r\nUser-Agent: RustBrave\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return Vec::new();
    }
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 64 * 1024 {
                    break;
                }
            }
            Err(_) => return Vec::new(),
        }
    }
    let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Vec::new();
    };
    let head = String::from_utf8_lossy(&raw[..sep]).to_lowercase();
    if !head.starts_with("http/1.1 200") && !head.starts_with("http/1.0 200") {
        return Vec::new();
    }
    let body = &raw[sep + 4..];
    let text = if head.contains("transfer-encoding: chunked") {
        String::from_utf8_lossy(&dechunk(body)).into_owned()
    } else {
        String::from_utf8_lossy(body).into_owned()
    };
    core::parse_suggest_response(&text, 8)
}

fn dechunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(nl) = rest.windows(2).position(|w| w == b"\r\n") {
        let size_text = String::from_utf8_lossy(&rest[..nl]);
        let size_part = size_text.trim().split(';').next().unwrap_or("0");
        let Ok(size) = usize::from_str_radix(size_part, 16) else {
            return out;
        };
        if size == 0 {
            return out;
        }
        let start = nl + 2;
        let end = (start + size).min(rest.len());
        out.extend_from_slice(&rest[start..end]);
        if end >= rest.len() {
            return out;
        }
        rest = &rest[(end + 2).min(rest.len())..];
    }
    out
}

fn start_filter_proxy(
    engine: &crate::core::SharedEngine,
    shared: &crate::proxy::SharedBlock,
) -> Option<u16> {
    // The proxy always runs (unless explicitly disabled): live
    // blocker/shields toggles are consulted per request through the
    // shared state, so no webview recreation is ever needed.
    if std::env::var("RUSTBRAVE_NO_PROXY").as_deref() == Ok("1") {
        return None;
    }
    match crate::proxy::start(std::sync::Arc::clone(engine), std::sync::Arc::clone(shared)) {
        Ok(handle) => {
            if std::env::var_os("RUSTBRAVE_DEBUG").is_some() {
                eprintln!(
                    "[rustbrave] filter proxy listening on 127.0.0.1:{}",
                    handle.port()
                );
            }
            Some(handle.port())
        }
        Err(error) => {
            eprintln!("rustbrave: filter proxy unavailable: {error}");
            None
        }
    }
}

fn proxy_config(port: u16) -> ProxyConfig {
    ProxyConfig::Http(ProxyEndpoint {
        host: "127.0.0.1".to_string(),
        port: port.to_string(),
    })
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect {
        position: PhysicalPosition::new(x.round() as i32, y.round() as i32).into(),
        size: PhysicalSize::new(w.max(0.0).round() as u32, h.max(0.0).round() as u32).into(),
    }
}

fn probe_viewport(view: &WebView, label: &str) {
    let label = label.to_string();
    let _ = view.evaluate_script_with_callback(
        "window.innerWidth+'x'+window.innerHeight+'@'+(window.devicePixelRatio||1)",
        move |result| eprintln!("[rustbrave] viewport {label} -> {result}"),
    );
}

fn js_json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())
}

/// Page-side media control script for a tab: applies to every
/// `<audio>`/`<video>` element in the document. None for unknown
/// actions. Volume is clamped to 0..=100.
fn media_eval(action: &str, value: u8) -> Option<String> {
    let all = "document.querySelectorAll('audio,video').forEach(function(e){try{";
    let done = "}catch(x){}})";
    Some(match action {
        "playpause" => format!(
            "{all}if(e.paused&&!e.ended){{var p=e.play();if(p&&p.catch)p.catch(function(){{}});}}else{{e.pause();}}{done}"
        ),
        "mute" => format!("{all}e.muted=true;{done}"),
        "unmute" => format!("{all}e.muted=false;{done}"),
        "volume" => {
            let v = f32::from(value.min(100)) / 100.0;
            format!("{all}e.volume={v};e.muted=false;{done}")
        }
        _ => return None,
    })
}

struct TabSpec {
    id: u64,
    bounds: (f64, f64, f64, f64),
    html: String,
    incognito: bool,
}

/// A built tab webview plus its WebView2-filter URL cell and token.
type BuiltTab = (WebView, Arc<Mutex<String>>, Option<i64>);

/// Per-process services a tab webview needs at creation time; bundled
/// so the builder signature stays readable as tabs gain features.
struct TabBuildCtx {
    proxy: EventLoopProxy<UserEvent>,
    downloads: SharedDownloads,
    engine: crate::core::SharedEngine,
    proxy_port: Option<u16>,
    block: crate::proxy::SharedBlock,
}

fn build_tab(
    context: &mut wry::WebContext,
    window: &Window,
    ctx: &TabBuildCtx,
    spec: TabSpec,
) -> Result<BuiltTab, String> {
    let TabSpec {
        id,
        bounds,
        html,
        incognito,
    } = spec;
    let proxy = &ctx.proxy;
    let shared = ctx.downloads.clone();
    let engine = ctx.engine.clone();
    let proxy_port = ctx.proxy_port;
    let shared_block = ctx.block.clone();
    let nav_proxy = proxy.clone();
    let nav_engine = engine.clone();
    let nav_block = shared_block.clone();
    let ipc_proxy = proxy.clone();
    let load_proxy = proxy.clone();
    let nw_proxy = proxy.clone();
    let mut builder = WebViewBuilder::new_with_web_context(context)
        .with_bounds(rect(bounds.0, bounds.1, bounds.2, bounds.3))
        .with_initialization_script(PAGE_SCRIPT)
        .with_new_window_req_handler(move |url, _features| {
            // Managed tab instead of an OS window: no uncontrolled
            // chrome, and the URL passes the same navigation checks as
            // any other tab load. Non-web schemes are denied.
            if url.starts_with("https://") || url.starts_with("http://") {
                let _ = nw_proxy.send_event(UserEvent::OpenInNewTab { url });
            }
            wry::NewWindowResponse::Deny
        })
        .with_on_page_load_handler(move |event, _url| {
            let started = matches!(event, PageLoadEvent::Started);
            let _ = load_proxy.send_event(UserEvent::PageLoad { tab: id, started });
        })
        .with_navigation_handler(move |url: String| {
            let decision = {
                let (on, off) = {
                    let s = nav_block.lock().unwrap_or_else(|p| p.into_inner());
                    (s.enabled, s.shields_off.clone())
                };
                let eng = core::lock_engine(&nav_engine);
                core::decide_blocked(&url, &eng, on, &off, Some(&url), "document")
            };
            if let Ok(Some(source)) = decision {
                // Verified, tab-attributed network block: the
                // navigation is refused here and counted alongside
                // proxy blocks (never inferred later by page script).
                crate::proxy::record_block(
                    &nav_block,
                    Some(id),
                    crate::proxy::BlockScope::Tab,
                    &favicon::keyed_host(&url),
                    &favicon::keyed_host(&url),
                    "document",
                    source.label(),
                    "navigation",
                    "network",
                );
                return false;
            }
            let _ = nav_proxy.send_event(UserEvent::Navigated { tab: id, url });
            true
        })
        .with_ipc_handler(move |req| {
            let _ = ipc_proxy.send_event(UserEvent::Ipc {
                from: Source::Tab(id),
                msg: req.body().clone(),
            });
        })
        .with_permission_handler(|kind| match kind {
            wry::PermissionKind::Notifications => wry::PermissionResponse::Deny,
            // Microphone/camera and everything else: leave the state
            // untouched so WebView2 shows its native prompt.
            _ => wry::PermissionResponse::Default,
        })
        .with_download_started_handler({
            let shared = shared.clone();
            let dl_proxy = proxy.clone();
            move |url: String, path: &mut PathBuf| -> bool {
                let dir = downloads_dir();
                let _ = std::fs::create_dir_all(&dir);
                let suggested = path.file_name().map(|s| s.to_string_lossy().into_owned());
                let base_name = core::download_name(&url, suggested.as_deref());
                let final_name = with_shared(&shared, |map| {
                    core::dedup_name(&base_name, |cand| {
                        dir.join(cand).exists()
                            || dir.join(core::partial_name(cand)).exists()
                            || map
                                .values()
                                .any(|r| r.final_name == cand && r.status != DlStatus::Failed)
                    })
                });
                let partial = dir.join(core::partial_name(&final_name));
                let dangerous = core::is_dangerous(&final_name);
                with_shared(&shared, |map| {
                    map.insert(
                        partial.clone(),
                        SharedDownload {
                            final_name,
                            url: url.clone(),
                            dangerous,
                            status: DlStatus::Downloading,
                        },
                    );
                });
                *path = partial.clone();
                let _ = dl_proxy.send_event(UserEvent::DownloadStarted { partial });
                true
            }
        })
        .with_download_completed_handler({
            let shared = shared.clone();
            let dl_proxy = proxy.clone();
            move |url: String, path: Option<PathBuf>, success: bool| {
                let Some(partial) = path else {
                    let _ = dl_proxy.send_event(UserEvent::DownloadFailed { url });
                    return;
                };
                let record = with_shared(&shared, |map| map.get(&partial).cloned());
                if success {
                    if let Some(rec) = record {
                        if rec.dangerous {
                            with_shared(&shared, |map| {
                                if let Some(r) = map.get_mut(&partial) {
                                    r.status = DlStatus::Held;
                                }
                            });
                        } else {
                            let dir = partial
                                .parent()
                                .map(Path::to_path_buf)
                                .unwrap_or_else(downloads_dir);
                            match promote_file(&dir, &partial, &rec.final_name) {
                                Ok(dest) => {
                                    let fname = dest
                                        .file_name()
                                        .map(|s| s.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| rec.final_name.clone());
                                    with_shared(&shared, |map| {
                                        if let Some(r) = map.get_mut(&partial) {
                                            r.status = DlStatus::Complete;
                                            r.final_name = fname;
                                        }
                                    });
                                }
                                Err(_) => with_shared(&shared, |map| {
                                    if let Some(r) = map.get_mut(&partial) {
                                        r.status = DlStatus::Failed;
                                    }
                                }),
                            }
                        }
                    }
                } else {
                    let _ = std::fs::remove_file(&partial);
                    with_shared(&shared, |map| {
                        if let Some(r) = map.get_mut(&partial) {
                            r.status = DlStatus::Failed;
                        }
                    });
                }
                let _ = dl_proxy.send_event(UserEvent::DownloadCompleted { partial });
            }
        });
    if let Some(port) = proxy_port {
        builder = builder.with_proxy_config(proxy_config(port));
    }
    builder = builder.with_incognito(incognito).with_html(html);
    let view = builder.build_as_child(window).map_err(|e| {
        format!("could not create browser view (is the WebView2 Runtime installed?): {e}")
    })?;
    // Native WebView2 interception for this tab (full-URL decisions
    // before the network stack; see webview2_filter). Registered
    // after creation but before any load_url navigation. The URL
    // cell is kept current by on_navigated/on_page.
    let url_cell = Arc::new(Mutex::new(String::new()));
    let wv_token = register_tab_filter(&view, &engine, &shared_block, id, &url_cell);
    Ok((view, url_cell, wv_token))
}

/// Register the per-tab WebResourceRequested filter (Windows only;
/// elsewhere the proxy remains the only interception layer).
#[allow(unused_variables)]
fn register_tab_filter(
    view: &WebView,
    engine: &crate::core::SharedEngine,
    block: &crate::proxy::SharedBlock,
    id: u64,
    url_cell: &Arc<Mutex<String>>,
) -> Option<i64> {
    #[cfg(windows)]
    {
        crate::webview2_filter::register(
            view,
            engine.clone(),
            block.clone(),
            Some(id),
            Some(url_cell.clone()),
            false,
        )
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn newtab_html(
    store: &Store,
    theme: &str,
    favicons: &HashMap<String, String>,
    incognito: bool,
    wallpaper: Option<&str>,
) -> String {
    let (bookmarks, tops, shortcuts) = newtab_payload(store, favicons, incognito);
    let mut html = String::from("<!doctype html><html lang=\"en\" data-theme=\"");
    html.push_str(theme);
    html.push_str("\"><head><meta charset=\"utf-8\">");
    html.push_str(NEWTAB_CSS);
    html.push_str("</head><body");
    if let Some(url) = wallpaper {
        // Base64 never contains a quote or a closing parenthesis, so the
        // URL is safe in both the attribute and url().
        html.push_str(" class=\"has-wall\" style=\"--nt-wall:url(");
        html.push_str(url);
        html.push_str(")\"");
    }
    html.push('>');
    html.push_str(&format!(
        "<img class=\"logo\" src=\"{}\" alt=\"RustBrave logo\">",
        logo_data_uri()
    ));
    html.push_str(NEWTAB_BODY);
    html.push_str("<script>window.rbInternal=true;var B=");
    html.push_str(&js_json(&bookmarks));
    html.push_str(";var T=");
    html.push_str(&js_json(&tops));
    html.push_str(";var S=");
    html.push_str(&js_json(&shortcuts));
    html.push_str(&format!(";var INC={};", u8::from(incognito)));
    html.push_str(NEWTAB_TAIL);
    html.push_str("</script></body></html>");
    html
}

/// The saved wallpaper as a data URL, or None when missing, unreadable,
/// oversized or not JPEG. Called when a New Tab is built and whenever
/// the wallpaper changes.
fn wallpaper_data_url() -> Option<String> {
    wallpaper_data_url_at(&crate::store::wallpaper_path())
}

/// Validation for `wallpaper_data_url`, split out so tests can use a
/// sandbox path instead of the real data dir.
fn wallpaper_data_url_at(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < 3 || bytes.len() > 2 * 1024 * 1024 || !bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return None;
    }
    Some(format!(
        "data:image/jpeg;base64,{}",
        favicon::base64_encode(&bytes)
    ))
}

/// Bookmark, recent-site and shortcut data for the New Tab.
///
/// Private windows return three empty lists regardless of the store
/// passed in. The caller already loads an empty store for incognito;
/// enforcing it here means a future caller cannot leak the profile's
/// lists into a private window by forgetting one argument.
fn newtab_payload(
    store: &Store,
    favicons: &HashMap<String, String>,
    incognito: bool,
) -> (
    Vec<serde_json::Value>,
    Vec<serde_json::Value>,
    Vec<serde_json::Value>,
) {
    if incognito {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let bookmarks: Vec<serde_json::Value> = store
        .bookmarks
        .iter()
        .rev()
        .take(24)
        .map(|b| {
            let host = favicon::keyed_host(&b.url);
            serde_json::json!({
                "t": b.title,
                "u": b.url,
                "f": favicons.get(&host).cloned().unwrap_or_default(),
            })
        })
        .collect();
    // Recent sites: most recent distinct hosts from history, with
    // their cached favicons when available.
    let mut seen_hosts = std::collections::HashSet::new();
    let mut tops: Vec<serde_json::Value> = Vec::new();
    for entry in store.history.iter().rev() {
        let host = favicon::keyed_host(&entry.url);
        if host.is_empty() || !seen_hosts.insert(host.clone()) {
            continue;
        }
        let title = if entry.title.is_empty() {
            host.clone()
        } else {
            entry.title.clone()
        };
        tops.push(serde_json::json!({
            "t": title,
            "u": entry.url,
            "f": favicons.get(&host).cloned().unwrap_or_default(),
        }));
        if tops.len() >= 8 {
            break;
        }
    }
    // User-managed shortcuts keep their saved order and never mix with
    // the history-derived recent list.
    let shortcuts: Vec<serde_json::Value> = store
        .shortcuts
        .iter()
        .map(|s| {
            let host = favicon::keyed_host(&s.url);
            serde_json::json!({
                "t": s.title,
                "u": s.url,
                "f": favicons.get(&host).cloned().unwrap_or_default(),
            })
        })
        .collect();
    (bookmarks, tops, shortcuts)
}

/// One-line, user-facing reason a shortcut mutation was refused.
fn shortcut_error_text(error: crate::store::ShortcutError) -> String {
    use crate::store::{MAX_SHORTCUTS, ShortcutError};
    match error {
        ShortcutError::InvalidUrl => "Enter a web address such as example.com.".to_string(),
        ShortcutError::Duplicate => "That site is already a shortcut.".to_string(),
        ShortcutError::Full => {
            format!("All {MAX_SHORTCUTS} shortcut slots are used. Remove one first.")
        }
        ShortcutError::NotFound => "That shortcut no longer exists.".to_string(),
    }
}

/// One-line filter-list status for the Shields panel, e.g.
/// "EasyList: 71,234 rules, updated 2026-12-15 · EasyPrivacy:
/// bundled starter (40 rules)". Only catalogued lists and their
/// starters are named; user lists stay in Settings.
fn lists_status_text() -> String {
    let mut parts: Vec<String> = Vec::new();
    for info in lists::infos() {
        if !info.catalogued {
            continue;
        }
        let rules = info.counts.map_or(0, |c| c.rules);
        let text = if info.starter {
            format!("{}: bundled starter ({rules} rules)", info.title)
        } else if info.meta.status.starts_with("error:") {
            format!("{}: update failed - keeping last good list", info.title)
        } else if info.meta.updated_at > 0 {
            format!(
                "{}: {rules} rules, updated {}",
                info.title,
                lists::fmt_date(info.meta.updated_at)
            )
        } else {
            format!("{}: not installed", info.title)
        };
        parts.push(text);
    }
    parts.join(" \u{00B7} ")
}

/// Plain-text diagnostic summary for the Settings About section:
/// versions, filter-list status, and verified counters only. Never
/// includes history, cookies, URLs visited, or page content.
fn diagnostics_text(app: &App) -> String {
    let runtime = wry::webview_version().unwrap_or_else(|_| "unknown".to_string());
    let (enabled, total, session) = {
        let s = app.shared_block.lock().unwrap_or_else(|p| p.into_inner());
        (s.enabled, s.total, s.session)
    };
    let proxy = app.proxy_port.map_or_else(
        || "disabled".to_string(),
        |port| format!("127.0.0.1:{port}"),
    );
    let mut out = format!(
        "RustBrave {}\nWebView2 runtime: {runtime}\nData directory: {}\nProxy: {proxy}\nBlocker: {}\nVerified network blocks: {total} all time ({session} this session)\nSearch engine: {}\nRemote suggestions: {}\nFilter lists:\n",
        env!("CARGO_PKG_VERSION"),
        crate::store::data_dir().display(),
        if enabled { "on" } else { "off" },
        app.settings_engine.as_str(),
        if app.suggest_remote { "on" } else { "off" },
    );
    for info in lists::infos() {
        let rules = info.counts.map_or(0, |c| c.rules);
        let updated = if info.starter {
            "bundled starter".to_string()
        } else if info.meta.updated_at > 0 {
            lists::fmt_date(info.meta.updated_at)
        } else {
            "never".to_string()
        };
        let status = if info.meta.status.is_empty() {
            "ok".to_string()
        } else {
            info.meta.status.clone()
        };
        out.push_str(&format!(
            "  {} ({}): {rules} rules, updated {updated}, status {status}\n",
            info.name, info.title
        ));
    }
    out.push_str("Privacy: no history, cookies, page content, or credentials are included.\n");
    out
}

/// What the settings page needs to render its controls.
fn settings_payload(app: &App) -> serde_json::Value {
    app.flush_block_total();
    let lists: Vec<serde_json::Value> = lists::infos()
        .iter()
        .map(|l| {
            serde_json::json!({
                "name": l.name,
                "title": l.title,
                "ok": l.counts.is_ok(),
                "rules": l.counts.as_ref().map(|c| c.rules).unwrap_or(0),
                "skipped": l.counts.as_ref().map(|c| c.skipped).unwrap_or(0),
                "starter": l.starter,
                "updated": if l.meta.updated_at > 0 {
                    lists::fmt_date(l.meta.updated_at)
                } else {
                    String::new()
                },
                "version": l.meta.version.clone().unwrap_or_default(),
                "status": l.meta.status.clone(),
            })
        })
        .collect();
    let exe_bytes = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);
    let (blocker_on, blocked_total) = {
        let s = app.shared_block.lock().unwrap_or_else(|p| p.into_inner());
        (s.enabled, s.total)
    };
    serde_json::json!({
        "theme": app.settings_theme,
        "engine": app.settings_engine.as_str(),
        "lists": lists,
        "version": env!("CARGO_PKG_VERSION"),
        "engine_name": "WebView2",
        "exe": format_size(exe_bytes),
        "blocker_on": blocker_on,
        "blocked_total": blocked_total,
        "suggest_remote": app.suggest_remote,
        "wallpaper": crate::store::wallpaper_path().exists(),
        "diag": diagnostics_text(app),
    })
}

fn settings_html(app: &App, theme: &str) -> String {
    let mut html = String::from("<!doctype html><html lang=\"en\" data-theme=\"");
    html.push_str(theme);
    html.push_str("\"><head><meta charset=\"utf-8\">");
    html.push_str(SETTINGS_CSS);
    html.push_str("</head><body>");
    html.push_str(&SETTINGS_BODY.replace("@@LOGO@@", logo_data_uri()));
    html.push_str("<script>window.rbInternal=true;var D=");
    html.push_str(&js_json(&settings_payload(app)));
    html.push_str(SETTINGS_TAIL);
    html.push_str("</script></body></html>");
    html
}

/// Resolve a stored theme value to the effective light/dark scheme,
/// consulting Windows when set to "system".
fn resolve_theme(stored: &str) -> &'static str {
    match stored {
        "dark" => "dark",
        "light" => "light",
        _ => {
            if system_prefers_dark().unwrap_or(false) {
                "dark"
            } else {
                "light"
            }
        }
    }
}

/// Windows personalization: true when apps should use dark mode.
/// Reads the registry via `reg query` (pure std, no crate, no unsafe).
fn system_prefers_dark() -> Option<bool> {
    let output = Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let index = text.find("AppsUseLightTheme")?;
    let hex = text[index..]
        .split_whitespace()
        .find(|token| token.starts_with("0x"))?;
    let value = u32::from_str_radix(hex.trim_start_matches("0x"), 16).ok()?;
    Some(value == 0)
}

fn ext_mime(ext: &str) -> &'static str {
    favicon::ext_mime(ext)
}

const PAGE_SCRIPT: &str = include_str!("ui/page.js");

const NEWTAB_CSS: &str = include_str!("ui/newtab.css");

const NEWTAB_BODY: &str = include_str!("ui/newtab.body.html");

const NEWTAB_TAIL: &str = include_str!("ui/newtab.js");

const SETTINGS_CSS: &str = include_str!("ui/settings.css");

const SETTINGS_BODY: &str = include_str!("ui/settings.body.html");

const SETTINGS_TAIL: &str = include_str!("ui/settings.js");

const CHROME_HTML: &str = include_str!("ui/chrome.html");

/// Floating-panel page hosted by the reusable native popup webview. Same
/// container ids and renderer functions as the in-chrome panels so
/// `refresh_chrome` can evaluate the same panel scripts into either
/// webview. The popup window is opaque (no transparency): the page
/// background is the panel surface color.
const PANEL_HTML: &str = include_str!("ui/panel.html");

#[cfg(test)]
mod tests {
    use super::{format_size, promote_file};
    use std::path::PathBuf;

    fn test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rustbrave-dl-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn promote_renames_and_dedups() {
        let dir = test_dir("promote");
        std::fs::write(dir.join("a.txt"), "old").unwrap();
        let partial = dir.join("a.txt.crdownload");
        std::fs::write(&partial, "new").unwrap();
        let dest = promote_file(&dir, &partial, "a.txt").unwrap();
        assert_eq!(dest.file_name().unwrap().to_string_lossy(), "a (1).txt");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "new");
        assert!(!partial.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn size_formats() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MB");
    }

    #[test]
    fn media_state_parses_page_reports() {
        let s = super::MediaState::parse(r#"{"p":1,"m":0,"v":42,"t":"Song"}"#).unwrap();
        assert!(s.playing);
        assert!(!s.muted);
        assert_eq!(s.volume, 42);
        assert_eq!(s.title, "Song");
        let d = super::MediaState::parse("{}").unwrap();
        assert_eq!(d, super::MediaState::default());
        let hot = super::MediaState::parse(r#"{"p":1,"v":250}"#).unwrap();
        assert_eq!(hot.volume, 100);
        assert!(super::MediaState::parse("not json").is_none());
    }

    #[test]
    fn media_eval_scripts_are_well_formed() {
        let mute = super::media_eval("mute", 0).unwrap();
        assert!(mute.contains("e.muted=true"));
        let vol = super::media_eval("volume", 50).unwrap();
        assert!(vol.contains("e.volume=0.5"));
        assert!(vol.contains("e.muted=false"));
        let clamped = super::media_eval("volume", 255).unwrap();
        assert!(clamped.contains("e.volume=1"));
        assert!(
            super::media_eval("playpause", 0)
                .unwrap()
                .contains("e.pause()")
        );
        assert!(super::media_eval("bogus", 0).is_none());
    }

    #[test]
    fn incognito_newtab_payload_never_contains_profile_lists() {
        let dir = test_dir("newtab-incognito");
        let mut store = crate::store::Store::load(&dir);
        store.bookmarks.push(crate::store::Bookmark {
            title: "Private Bookmark".into(),
            url: "https://bm.example/".into(),
            ts: 1,
        });
        store.history.push(crate::store::HistoryEntry {
            url: "https://recent.example/".into(),
            title: "Recent".into(),
            ts: 1,
        });
        store.add_shortcut("Shortcut", "shortcut.example").unwrap();
        let favicons = std::collections::HashMap::new();
        let (b, t, s) = super::newtab_payload(&store, &favicons, false);
        assert_eq!((b.len(), t.len(), s.len()), (1, 1, 1));
        let (b, t, s) = super::newtab_payload(&store, &favicons, true);
        assert!(b.is_empty() && t.is_empty() && s.is_empty());
        // Defence in depth: even if a caller one day passes the real
        // store, a private New Tab must not carry profile URLs.
        let html = super::newtab_html(&store, "dark", &favicons, true, None);
        assert!(!html.contains("bm.example"));
        assert!(!html.contains("recent.example"));
        assert!(!html.contains("shortcut.example"));
        assert!(html.contains("var S=[]"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wallpaper_data_url_rejects_invalid_files() {
        let dir = test_dir("wallpaper");
        let path = dir.join("wallpaper.jpg");
        // Missing file.
        assert!(super::wallpaper_data_url_at(&path).is_none());
        // Not JPEG.
        std::fs::write(&path, b"PNG-not-really").unwrap();
        assert!(super::wallpaper_data_url_at(&path).is_none());
        // A real JPEG header round-trips into a data URL.
        std::fs::write(&path, [0xFFu8, 0xD8, 0xFF, 0xE0, 0x42]).unwrap();
        let url = super::wallpaper_data_url_at(&path).unwrap();
        assert!(url.starts_with("data:image/jpeg;base64,"));
        // An oversized payload is refused.
        let big: Vec<u8> = [0xFF, 0xD8, 0xFF]
            .into_iter()
            .chain(std::iter::repeat_n(0, 2 * 1024 * 1024 + 1))
            .collect();
        std::fs::write(&path, big).unwrap();
        assert!(super::wallpaper_data_url_at(&path).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
